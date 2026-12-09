// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Pages of key envelopes (internal/messenger-wire.md §4, «Страницы
//! конвертов»).
//!
//! An operation that brings a key carries one envelope per holder of it.
//! While they fit one event of the relay they ride beside the operation,
//! as they always did. When they do not, they travel in pages: events of
//! `KIND_GROUP_KEY_PAGE`, sealed with the key the operation is sealed
//! with, and the signed operation names them (`Op::pages`) by their event
//! ids, each with the first of its recipients.
//!
//! This module is the format of a page and its check against the
//! operation that named it. A page is bytes, not JSON: the seal of a group
//! event is base64 already, and an envelope in base64 inside it would pay
//! for the text twice.
//!
//! ```text
//! page = 0x01 ‖ group id (32) ‖ key id (16) ‖ author (32)
//!      ‖ index u16 BE ‖ count u16 BE ‖ n u16 BE
//!      ‖ n × ( to (32) ‖ len u16 BE ‖ envelope (len) )
//! ```
//!
//! The reader is strict: the version, exact lengths, no byte after the
//! last envelope, recipients in ascending order, an index below the count.

use crate::op::{KeyId, Op, PageRef, MAX_PAGES};
use crate::wire::{self, SecretEnvelope};
use messenger_core::outbound::WireEvent;
use messenger_core::{MessengerError, PubKey, Result};
use nostr::key::Keys;
use nostr::prelude::Event;

/// The first byte of a page: the version of its format.
pub const PAGE_FORMAT: u8 = 0x01;

/// An operation rides in one event, envelopes beside it, while its
/// content before the seal (the JSON of `wire::Payload`) is no longer
/// than this. Sealed, that is 128 040 characters of base64 and about 700
/// bytes of the event around them: under the 131 072 bytes a relay takes.
/// About 368 classical envelopes; 55 hybrid ones.
///
/// A rule of the writer. The reader takes an operation in either form.
pub const SINGLE_PAYLOAD_MAX: usize = 96_000;

/// How large a page is made, before the seal: 198 classical envelopes
/// (165 bytes each in a page) or 26 hybrid ones (1254). A smaller page is
/// less for each recipient to download and more events for the author.
///
/// A rule of the writer. The reader takes a page of any size that fits an
/// event.
pub const PAGE_PLAIN_MAX: usize = 32_768;

/// The refusal of an operation whose envelopes do not fit even in pages:
/// more pages than an operation may name, or a list of pages that does
/// not fit the event of the operation.
pub const ERR_TOO_MANY: &str = "group_keys_too_many";

const HEADER_LEN: usize = 1 + 32 + 16 + 32 + 2 + 2 + 2;

#[cfg(test)]
thread_local! {
    /// Tests: another limit for one event, so that a group of three pages.
    pub(crate) static SINGLE_MAX: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Tests: another size of a page.
    pub(crate) static PAGE_MAX: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn single_payload_max() -> usize {
    #[cfg(test)]
    if let Some(n) = SINGLE_MAX.with(|c| c.get()) {
        return n;
    }
    SINGLE_PAYLOAD_MAX
}

fn page_plain_max() -> usize {
    #[cfg(test)]
    if let Some(n) = PAGE_MAX.with(|c| c.get()) {
        return n;
    }
    PAGE_PLAIN_MAX
}

fn invalid(what: &str) -> MessengerError {
    MessengerError::Invalid(format!("group wire: page: {what}"))
}

/// One page, out of its seal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub group_id: String,
    /// The key the operation announces (`Op::key`).
    pub key: KeyId,
    /// The author of the operation.
    pub author: PubKey,
    /// The place of the page in the list of the operation, from 0.
    pub index: u16,
    /// How many pages the operation names.
    pub count: u16,
    /// In ascending order of `to`, at least one.
    pub envelopes: Vec<SecretEnvelope>,
}

fn fixed(hex_text: &str, len: usize, what: &str) -> Result<Vec<u8>> {
    match hex::decode(hex_text) {
        Ok(b) if b.len() == len && hex_text.bytes().all(|c| !c.is_ascii_uppercase()) => Ok(b),
        _ => Err(invalid(what)),
    }
}

impl Page {
    /// The bytes that are sealed. Refuses what the reader would refuse.
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.envelopes.is_empty() || self.envelopes.len() > usize::from(u16::MAX) {
            return Err(invalid("envelopes"));
        }
        if self.count == 0 || usize::from(self.count) > MAX_PAGES || self.index >= self.count {
            return Err(invalid("index"));
        }
        let mut out = Vec::with_capacity(HEADER_LEN + self.envelopes.len() * 165);
        out.push(PAGE_FORMAT);
        out.extend(fixed(&self.group_id, 32, "group id")?);
        out.extend(fixed(&self.key.0, 16, "key id")?);
        out.extend(fixed(self.author.as_hex(), 32, "author")?);
        out.extend(self.index.to_be_bytes());
        out.extend(self.count.to_be_bytes());
        out.extend((self.envelopes.len() as u16).to_be_bytes());
        let mut last: Option<&str> = None;
        for e in &self.envelopes {
            if last.is_some_and(|l| l >= e.to.as_hex()) {
                return Err(invalid("recipients out of order"));
            }
            last = Some(e.to.as_hex());
            let bytes = e.bytes().ok_or_else(|| invalid("envelope"))?;
            if bytes.is_empty() || bytes.len() > usize::from(u16::MAX) {
                return Err(invalid("envelope length"));
            }
            out.extend(fixed(e.to.as_hex(), 32, "recipient")?);
            out.extend((bytes.len() as u16).to_be_bytes());
            out.extend(bytes);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        struct Reader<'a>(&'a [u8]);
        impl<'a> Reader<'a> {
            fn take(&mut self, n: usize) -> Result<&'a [u8]> {
                if self.0.len() < n {
                    return Err(invalid("truncated"));
                }
                let (head, rest) = self.0.split_at(n);
                self.0 = rest;
                Ok(head)
            }
            fn u16(&mut self) -> Result<u16> {
                let b = self.take(2)?;
                Ok(u16::from_be_bytes([b[0], b[1]]))
            }
        }
        let mut r = Reader(bytes);
        if r.take(1)? != [PAGE_FORMAT] {
            return Err(invalid("format"));
        }
        let group_id = hex::encode(r.take(32)?);
        let key = KeyId(hex::encode(r.take(16)?));
        let author = PubKey::parse(&hex::encode(r.take(32)?)).ok_or_else(|| invalid("author"))?;
        let index = r.u16()?;
        let count = r.u16()?;
        let n = r.u16()?;
        if count == 0 || usize::from(count) > MAX_PAGES || index >= count {
            return Err(invalid("index"));
        }
        if n == 0 {
            return Err(invalid("envelopes"));
        }
        let mut envelopes: Vec<SecretEnvelope> = Vec::with_capacity(usize::from(n).min(bytes.len() / 35));
        for _ in 0..n {
            let to = PubKey::parse(&hex::encode(r.take(32)?)).ok_or_else(|| invalid("recipient"))?;
            let len = usize::from(r.u16()?);
            if len == 0 {
                return Err(invalid("envelope length"));
            }
            if envelopes.last().is_some_and(|l| l.to.as_hex() >= to.as_hex()) {
                return Err(invalid("recipients out of order"));
            }
            envelopes.push(SecretEnvelope::from_bytes(to, r.take(len)?));
        }
        if !r.0.is_empty() {
            return Err(invalid("trailing bytes"));
        }
        Ok(Self { group_id, key, author, index, count, envelopes })
    }

    /// Is this the page the operation names at `index`? The id of the
    /// event is the caller's to compare; this is everything the page says
    /// about itself: the group, the key the operation announces, its
    /// author, the place in the list and the length of the list, the
    /// first recipient the list gives, and no recipient at or past the
    /// first of the next page. A page another operation named — of
    /// another author, another key, or at another place — fails here.
    pub fn check(&self, op: &Op, index: usize) -> Result<()> {
        let named = op.pages.get(index).ok_or_else(|| invalid("not in the list"))?;
        if self.group_id != op.group_id {
            return Err(invalid("of another group"));
        }
        if op.key.as_ref() != Some(&self.key) {
            return Err(invalid("of another key"));
        }
        if self.author != op.author {
            return Err(invalid("of another author"));
        }
        if usize::from(self.index) != index || usize::from(self.count) != op.pages.len() {
            return Err(invalid("at another place"));
        }
        let (Some(first), Some(last)) = (self.envelopes.first(), self.envelopes.last()) else {
            return Err(invalid("envelopes"));
        };
        if first.to != named.from {
            return Err(invalid("does not start where the list says"));
        }
        if op.pages.get(index + 1).is_some_and(|next| last.to.as_hex() >= next.from.as_hex()) {
            return Err(invalid("runs into the next page"));
        }
        Ok(())
    }

    /// The envelope of `who`, if the page holds one.
    pub fn envelope_of(&self, who: &PubKey) -> Option<&SecretEnvelope> {
        self.envelopes.binary_search_by(|e| e.to.as_hex().cmp(who.as_hex())).ok().map(|i| &self.envelopes[i])
    }
}

/// The envelopes of one operation cut into pages: sorted by recipient,
/// each page filled to `PAGE_PLAIN_MAX`. Two envelopes to one recipient
/// are a mistake of the caller.
pub fn split(group_id: &str, key: &KeyId, author: &PubKey, mut envelopes: Vec<SecretEnvelope>) -> Result<Vec<Page>> {
    envelopes.sort_by(|a, b| a.to.as_hex().cmp(b.to.as_hex()));
    if envelopes.windows(2).any(|w| w[0].to == w[1].to) {
        return Err(invalid("two envelopes to one recipient"));
    }
    let max = page_plain_max();
    let mut cut: Vec<Vec<SecretEnvelope>> = Vec::new();
    let mut size = 0usize;
    for e in envelopes {
        let len = 32 + 2 + e.bytes().ok_or_else(|| invalid("envelope"))?.len();
        match cut.last_mut() {
            Some(page) if size + len <= max => {
                page.push(e);
                size += len;
            }
            _ => {
                cut.push(vec![e]);
                size = HEADER_LEN + len;
            }
        }
    }
    if cut.len() > MAX_PAGES {
        return Err(MessengerError::Invalid(ERR_TOO_MANY.into()));
    }
    let count = cut.len() as u16;
    Ok(cut
        .into_iter()
        .enumerate()
        .map(|(i, envelopes)| Page { group_id: group_id.to_string(), key: key.clone(), author: author.clone(), index: i as u16, count, envelopes })
        .collect())
}

/// An operation of mine with its envelopes, as it goes to the relay.
pub struct Sealed {
    /// The operation as signed: with its pages named when it has any.
    pub op: Op,
    pub signed: Event,
    /// To publish, in this order: the pages first, the operation after
    /// them, so that whoever hears the operation finds its page there.
    pub events: Vec<WireEvent>,
    /// How many of `events` are pages.
    pub pages: usize,
}

/// Sign and seal an operation of mine with its envelopes.
///
/// While everything fits one event (`SINGLE_PAYLOAD_MAX`) the operation
/// is what it always was, byte for byte: the envelopes beside it, no
/// pages. Otherwise the envelopes are cut into pages, each sealed with
/// the same key, and the operation is signed over their ids.
pub fn seal_operation(keys: &Keys, group_id: &str, sealing: &crate::keys::GroupKey, op: Op, envelopes: Vec<SecretEnvelope>) -> Result<Sealed> {
    let signed = wire::sign_op(keys, &op)?;
    if envelopes.is_empty() || wire::op_payload_len(&signed, &envelopes)? <= single_payload_max() {
        let events = wire::seal_op_all(group_id, sealing, &signed, envelopes, keys)?;
        return Ok(Sealed { op, signed, events, pages: 0 });
    }
    let key = op.key.clone().ok_or_else(|| invalid("envelopes without a key"))?;
    let pages = split(group_id, &key, &op.author, envelopes)?;
    let mut events = Vec::with_capacity(pages.len() + 1);
    let mut named = Vec::with_capacity(pages.len());
    for page in &pages {
        let event = wire::seal_page(group_id, sealing, &page.encode()?, op.created_at, keys)?;
        named.push(PageRef { id: event.id.as_hex().to_string(), from: page.envelopes[0].to.clone() });
        events.push(event);
    }
    let count = events.len();
    let op = op.with_pages(named);
    let signed = wire::sign_op(keys, &op)?;
    if wire::op_payload_len(&signed, &[])? > SINGLE_PAYLOAD_MAX {
        return Err(MessengerError::Invalid(ERR_TOO_MANY.into()));
    }
    events.extend(wire::seal_op_all(group_id, sealing, &signed, vec![], keys)?);
    Ok(Sealed { op, signed, events, pages: count })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::GroupKey;
    use crate::op::{OpBody, OpId};

    const GID: &str = "00000000000000000000000000000000000000000000000000000000000000aa";

    fn pk(c: &str) -> PubKey {
        PubKey::parse(&c.repeat(64)[..64]).unwrap()
    }

    fn key_id(n: u8) -> KeyId {
        KeyId(hex::encode([n; 16]))
    }

    fn envelope(to: &str, first: u8, len: usize) -> SecretEnvelope {
        let mut bytes = vec![first];
        bytes.extend((1..len).map(|i| i as u8));
        SecretEnvelope::from_bytes(pk(to), &bytes)
    }

    fn page() -> Page {
        Page {
            group_id: GID.into(),
            key: key_id(0x11),
            author: pk("a"),
            index: 1,
            count: 3,
            envelopes: vec![envelope("b", wire::ENVELOPE_NIP44, 4), envelope("c", wire::ENVELOPE_HYBRID, 3)],
        }
    }

    #[test]
    fn a_page_golden_bytes() {
        let bytes = page().encode().unwrap();
        let want = [
            "01",
            GID,
            &"11".repeat(16),
            &"a".repeat(64),
            "0001",
            "0003",
            "0002",
            &"b".repeat(64),
            "0004",
            "02010203",
            &"c".repeat(64),
            "0003",
            "510102",
        ]
        .concat();
        assert_eq!(hex::encode(&bytes), want);
        assert_eq!(bytes.len(), HEADER_LEN + (34 + 4) + (34 + 3));
        assert_eq!(Page::decode(&bytes).unwrap(), page());
        // Envelopes of both kinds sit side by side, each told by its
        // first byte.
        let back = Page::decode(&bytes).unwrap();
        assert_eq!(back.envelopes[0].bytes().unwrap()[0], wire::ENVELOPE_NIP44);
        assert_eq!(back.envelopes[1].bytes().unwrap()[0], wire::ENVELOPE_HYBRID);
        assert_eq!(back.envelope_of(&pk("c")), Some(&back.envelopes[1]));
        assert_eq!(back.envelope_of(&pk("d")), None);
    }

    #[test]
    fn the_reader_of_a_page_is_strict() {
        let good = page().encode().unwrap();
        let refused = |bytes: &[u8], why: &str| assert!(Page::decode(bytes).is_err(), "{why}");
        refused(&[], "empty");
        // Every cut of a good page is refused, and so is every byte added.
        for n in 0..good.len() {
            refused(&good[..n], &format!("cut at {n}"));
        }
        let mut longer = good.clone();
        longer.push(0);
        refused(&longer, "a trailing byte");
        let patch = |at: usize, with: &[u8]| {
            let mut b = good.clone();
            b[at..at + with.len()].copy_from_slice(with);
            b
        };
        refused(&patch(0, &[0x02]), "another format");
        refused(&patch(0, &[0x00]), "format zero");
        refused(&patch(81, &[0, 3]), "index at the count");
        refused(&patch(81, &[0, 9]), "index past the count");
        refused(&patch(83, &[0, 0]), "no pages at all");
        refused(&patch(83, &[4, 1]), "more pages than an operation may name");
        refused(&patch(85, &[0, 0]), "no envelopes");
        refused(&patch(85, &[0, 1]), "fewer envelopes than there are");
        refused(&patch(85, &[0, 3]), "more envelopes than there are");
        refused(&patch(87 + 32, &[0, 0]), "an empty envelope");
        refused(&patch(87 + 32, &[0, 5]), "a length that eats the next");
        // Recipients out of order, and the same one twice.
        let mut swapped = page();
        swapped.envelopes.swap(0, 1);
        assert!(swapped.encode().is_err());
        let b = "b".repeat(64);
        refused(&patch(87 + 38, &hex::decode(&b).unwrap()), "the same recipient twice");
        refused(&patch(87 + 38, &hex::decode("a".repeat(64)).unwrap()), "descending");
        // What the writer refuses to make.
        let bad = |f: &dyn Fn(&mut Page)| {
            let mut p = page();
            f(&mut p);
            assert!(p.encode().is_err());
        };
        bad(&|p| p.envelopes.clear());
        bad(&|p| p.index = 3);
        bad(&|p| p.count = 0);
        bad(&|p| p.count = 2000);
        bad(&|p| p.group_id = "g1".into());
        bad(&|p| p.group_id = "AA".repeat(32));
        bad(&|p| p.key = KeyId("k".into()));
        bad(&|p| p.envelopes[0].ct = "not base64!".into());
        bad(&|p| p.envelopes[0].ct = String::new());
    }

    #[test]
    fn a_page_is_checked_against_the_operation_that_names_it() {
        let named = |pages: &[(&str, &str)]| {
            Op::new(GID, &pk("a"), vec![OpId("11".into())], 5, OpBody::RotateKey)
                .with_key(key_id(0x11))
                .with_pages(pages.iter().map(|(id, from)| PageRef { id: id.repeat(64), from: pk(from) }).collect())
        };
        let op = named(&[("1", "1"), ("2", "b"), ("3", "d")]);
        let p = page();
        p.check(&op, 1).unwrap();
        // The same page at another place of the list, or in a list of
        // another length.
        assert!(p.check(&op, 0).is_err());
        assert!(p.check(&op, 2).is_err());
        assert!(p.check(&op, 3).is_err());
        assert!(p.check(&named(&[("1", "1"), ("2", "b")]), 1).is_err());
        // Named by an operation of another author, another key, another group.
        let mut other = op.clone();
        other.author = pk("e");
        assert!(p.check(&other, 1).is_err());
        let mut other = op.clone();
        other.key = Some(key_id(0x22));
        assert!(p.check(&other, 1).is_err());
        let mut other = op.clone();
        other.key = None;
        assert!(p.check(&other, 1).is_err());
        let mut other = op.clone();
        other.group_id = "ff".repeat(32);
        assert!(p.check(&other, 1).is_err());
        // It has to start where the list says and end before the next page.
        assert!(p.check(&named(&[("1", "1"), ("2", "a"), ("3", "d")]), 1).is_err(), "the list says an earlier start");
        assert!(p.check(&named(&[("1", "1"), ("2", "c"), ("3", "d")]), 1).is_err(), "the list says a later start");
        assert!(p.check(&named(&[("1", "1"), ("2", "b"), ("3", "c")]), 1).is_err(), "its last recipient is the first of the next");
        let mut last = page();
        last.index = 2;
        assert!(last.check(&named(&[("1", "1"), ("2", "2"), ("3", "b")]), 2).is_ok(), "the last page has no next");
    }

    #[test]
    fn envelopes_are_cut_into_pages_in_the_order_of_their_recipients() {
        let recipients: Vec<String> = (0..500u32).map(|i| format!("{:064x}", (i * 7919) % 1009)).collect();
        let envelopes: Vec<SecretEnvelope> = recipients.iter().map(|r| SecretEnvelope::from_bytes(PubKey::parse(r).unwrap(), &[wire::ENVELOPE_NIP44; 131])).collect();
        let pages = split(GID, &key_id(1), &pk("a"), envelopes.clone()).unwrap();
        // 198 classical envelopes fill a page.
        assert_eq!(pages.iter().map(|p| p.envelopes.len()).collect::<Vec<_>>(), vec![198, 198, 104]);
        let mut all: Vec<String> = Vec::new();
        for (i, p) in pages.iter().enumerate() {
            assert_eq!((usize::from(p.index), usize::from(p.count)), (i, 3));
            let bytes = p.encode().unwrap();
            assert!(bytes.len() <= PAGE_PLAIN_MAX, "{}", bytes.len());
            assert_eq!(&Page::decode(&bytes).unwrap(), p);
            all.extend(p.envelopes.iter().map(|e| e.to.as_hex().to_string()));
        }
        let mut sorted = recipients.clone();
        sorted.sort();
        assert_eq!(all, sorted, "every recipient once, in order");
        // 26 hybrid envelopes fill one.
        let hybrid: Vec<SecretEnvelope> = recipients.iter().take(60).map(|r| SecretEnvelope::from_bytes(PubKey::parse(r).unwrap(), &[wire::ENVELOPE_HYBRID; 1220])).collect();
        assert_eq!(split(GID, &key_id(1), &pk("a"), hybrid).unwrap().iter().map(|p| p.envelopes.len()).collect::<Vec<_>>(), vec![26, 26, 8]);
        // One recipient twice is nobody's page.
        let mut twice = envelopes.clone();
        twice.push(envelopes[0].clone());
        assert!(split(GID, &key_id(1), &pk("a"), twice).is_err());
        // More pages than an operation may name.
        PAGE_MAX.with(|c| c.set(Some(1)));
        let many: Vec<SecretEnvelope> = (0..=MAX_PAGES).map(|i| SecretEnvelope::from_bytes(PubKey::parse(&format!("{i:064x}")).unwrap(), &[2, 1])).collect();
        let fits = split(GID, &key_id(1), &pk("a"), many[..MAX_PAGES].to_vec()).unwrap();
        assert_eq!(fits.len(), MAX_PAGES, "an envelope larger than a page goes alone");
        let err = split(GID, &key_id(1), &pk("a"), many).unwrap_err();
        PAGE_MAX.with(|c| c.set(None));
        assert!(matches!(err, MessengerError::Invalid(code) if code == ERR_TOO_MANY));
    }

    /// The whole of it at the wire: an operation with pages as it is
    /// published, opened by a recipient the way the receiver does.
    #[test]
    fn a_paged_operation_round_trips_at_the_wire() {
        let alice = Keys::generate();
        let me = PubKey::parse(&alice.public_key().to_hex()).unwrap();
        let members: Vec<Keys> = (0..400).map(|_| Keys::generate()).collect();
        let sealing = GroupKey::generate().unwrap();
        let new = GroupKey::generate().unwrap();
        let op = Op::new(GID, &me, vec![OpId("11".repeat(32))], 1_700_000_000, OpBody::RotateKey).with_key(new.id());
        let envelopes: Vec<SecretEnvelope> =
            members.iter().map(|m| wire::envelope_for(&alice, &PubKey::parse(&m.public_key().to_hex()).unwrap(), new.as_bytes()).unwrap()).collect();
        // 300 fit one event, and the operation is the one of before.
        let single = seal_operation(&alice, GID, &sealing, op.clone(), envelopes[..300].to_vec()).unwrap();
        assert_eq!((single.pages, single.events.len(), single.op.v), (0, 1, 1));
        assert_eq!(single.op, op);
        assert!(single.events[0].json.to_string().len() < 131_072);
        // 400 do not.
        let paged = seal_operation(&alice, GID, &sealing, op.clone(), envelopes.clone()).unwrap();
        assert_eq!((paged.pages, paged.events.len(), paged.op.v), (3, 4, 3));
        assert_eq!(paged.op.pages.len(), 3);
        for (event, named) in paged.events.iter().zip(&paged.op.pages) {
            assert_eq!(event.json["kind"], wire::KIND_GROUP_KEY_PAGE);
            assert_eq!(event.id.as_hex(), named.id);
            assert_eq!(event.json["created_at"], 1_700_000_000);
            assert!(event.json.to_string().len() < 131_072);
        }
        let last = paged.events.last().unwrap();
        assert_eq!(last.json["kind"], wire::KIND_GROUP_JOURNAL);
        let wire::Opened::Op { op: read, envelopes: beside, .. } = wire::open(GID, &sealing, last.json["content"].as_str().unwrap()).unwrap() else { panic!("an operation") };
        assert_eq!(read, paged.op);
        assert!(beside.is_empty(), "no envelope rides beside an operation with pages");
        // Every member finds one page by the list and their key in it.
        for m in &members {
            let who = PubKey::parse(&m.public_key().to_hex()).unwrap();
            let (i, named) = read.page_of(&who).unwrap();
            let event = paged.events.iter().find(|e| e.id.as_hex() == named.id).unwrap();
            let page = Page::decode(&sealing.open(event.json["content"].as_str().unwrap()).unwrap()).unwrap();
            page.check(&read, i).unwrap();
            let bytes = wire::open_envelope_of(m, None, &wire::EnvelopeContext::of(&read).unwrap(), page.envelope_of(&who).unwrap()).unwrap();
            assert_eq!(wire::check_key(read.key.as_ref().unwrap(), &bytes).unwrap(), new);
        }
        // A page is not a payload: the reader of the journal refuses it.
        assert!(wire::open(GID, &sealing, paged.events[0].json["content"].as_str().unwrap()).is_err());
    }

    /// What an operation costs on the relay and for one recipient, for
    /// the table of internal/messenger-wire.md.
    #[test]
    fn what_a_paged_operation_costs() {
        let alice = Keys::generate();
        let me = PubKey::parse(&alice.public_key().to_hex()).unwrap();
        let sealing = GroupKey::generate().unwrap();
        let new = GroupKey::generate().unwrap();
        let op = Op::new(GID, &me, vec![OpId("11".repeat(32))], 1_700_000_000, OpBody::RotateKey).with_key(new.id());
        let cost = |n: usize, hybrid: bool| {
            let envelopes: Vec<SecretEnvelope> = (0..n)
                .map(|i| {
                    let to = PubKey::parse(&hex::encode(sha2::Sha256::digest((i as u64).to_be_bytes()))).unwrap();
                    SecretEnvelope::from_bytes(to, &if hybrid { vec![wire::ENVELOPE_HYBRID; 1220] } else { vec![wire::ENVELOPE_NIP44; 131] })
                })
                .collect();
            let sealed = seal_operation(&alice, GID, &sealing, op.clone(), envelopes).unwrap();
            let sizes: Vec<usize> = sealed.events.iter().map(|e| e.json.to_string().len()).collect();
            assert!(sizes.iter().all(|s| *s < 131_072), "{sizes:?}");
            let pages = &sizes[..sealed.pages];
            (sealed.pages, sizes.iter().sum::<usize>(), sizes[sealed.pages], pages.iter().copied().max().unwrap_or(0))
        };
        use sha2::Digest as _;
        // (pages, bytes on the relay, the event of the operation, the largest page)
        let (pages, total, op_event, page) = cost(300, false);
        assert_eq!((pages, page), (0, 0));
        assert!((100_000..110_000).contains(&total) && total == op_event, "{total}");
        let (pages, total, op_event, page) = cost(1000, false);
        assert_eq!(pages, 6);
        assert!((220_000..232_000).contains(&total), "{total}");
        assert!((2_000..4_000).contains(&op_event), "{op_event}");
        assert!((43_000..45_500).contains(&page), "{page}");
        let (pages, total, op_event, page) = cost(300, true);
        assert_eq!(pages, 12);
        assert!((500_000..525_000).contains(&total), "{total}");
        assert!((3_000..5_000).contains(&op_event), "{op_event}");
        assert!((43_000..45_500).contains(&page), "{page}");
        let (pages, total, op_event, page) = cost(1000, true);
        assert_eq!(pages, 39);
        assert!((1_650_000..1_750_000).contains(&total), "{total}");
        assert!((9_000..12_000).contains(&op_event), "{op_event}");
        assert!((43_000..45_500).contains(&page), "{page}");
        // The single event ends where the pages begin: 55 hybrid envelopes
        // still ride beside the operation, 56 do not.
        assert_eq!(cost(55, true).0, 0);
        assert_eq!(cost(56, true).0, 3);
        assert_eq!(cost(368, false).0, 0);
        assert_eq!(cost(369, false).0, 2);
    }
}
