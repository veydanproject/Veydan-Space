// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The origin of a vault (`origin.bin`, internal/cloud-recovery.md 14.3):
//! how the vault came to be and what is known of the ways to its key that
//! go round its passphrase. The manifest is frozen and cannot say it; this
//! object lies beside the frozen ones, sealed as the name of a device is
//! (an envelope of the kind of a blob under the blob key, with an ident of
//! its own), so only a holder of the master key writes it and whoever
//! reads it with that key can believe it.
//!
//! A vault without the object is one no build that knows of origins has
//! touched. A build before them neither reads nor removes it.

use crate::{Result, SyncError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The key of the object, relative to the root of the vault.
pub const ORIGIN_KEY: &str = "origin.bin";
/// The ident of its envelope.
pub(crate) const ORIGIN_IDENT: &str = "vault/origin";
/// The version this build writes and reads.
pub const ORIGIN_VERSION: u32 = 1;

/// How the vault came to be.
pub mod kind {
    /// Made under a passphrase of the second kind from its first byte.
    pub const BORN: &str = "born";
    /// Lived under a passphrase derived from the identity alone; its
    /// manifest was wrapped again at `at`.
    pub const REWRAPPED: &str = "rewrapped";
    /// Carried over from another vault (`from`), finished at `at`.
    pub const MOVED: &str = "moved";
}

/// One way to the master key that goes round the passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exposed {
    /// The word of the way (`escrow_shares`).
    pub why: String,
    /// When it was noticed, unix seconds.
    pub at: u64,
}

/// The vault this one was carried over from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct From {
    pub vault_id: String,
    /// That vault and those before it, the nearest first.
    #[serde(default)]
    pub ancestors: Vec<String>,
    /// The file of each device's log the carry ended at.
    #[serde(default)]
    pub carried: std::collections::BTreeMap<String, u64>,
}

/// The vault this one was started in the place of, nothing of it carried
/// (internal/cloud-recovery.md 14.13): no key of the account opened it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Replaced {
    pub vault_id: String,
    /// The catalogue that vault lives in; empty: the root.
    #[serde(default)]
    pub root: String,
    /// When the root was pointed to this vault, unix seconds.
    #[serde(default)]
    pub at: u64,
    /// The manifest of the root as it was before it was pointed to this
    /// vault, base64: what puts the vault named back in its place while it
    /// still lies in the storage. The device that made the start keeps the
    /// same bytes; here they outlive it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_before: Option<String>,
}

/// The seal of the claim of an origin by the secret of the account
/// (internal/cloud-recovery.md 14.3): the master key alone does not make
/// it. The key of the MAC is the caller's; here are only the bytes it is
/// made over ([`Origin::claim`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seal {
    /// The generation of the secret whose key made the MAC.
    pub generation: u32,
    /// HMAC-SHA256 over [`Origin::claim`], lowercase hex.
    pub mac: String,
}

/// A lift no sign of its address rises above ([`Origin::lift_escrow_over`]):
/// the words of that address were issued anew, and the build that wrote
/// under them does not know the new ones.
pub const ESCROW_OVER_FOR_GOOD: u32 = u32::MAX;

/// The most lifts an origin keeps once nothing stands under them
/// ([`Origin::prune_escrow_over_lifts`]): a lift is a line for ever
/// otherwise, and an origin opens to no more than a fixed size.
pub const ESCROW_OVER_LIFTS_KEPT: usize = 32;

/// The most an origin opens to ([`crate::Engine::read_origin`]), and so
/// the most that is written: a few hundred bytes of JSON today.
pub const ORIGIN_MAX: usize = 64 * 1024;

/// The signs and the lifts as they read: an address, in hex, with its
/// count. An entry that does not read as that is no entry, and the others
/// stay: the one sign with the generation of a key that a build of the
/// branch of 2026-12-07 wrote for a day (`address`, `generation`) reads
/// as no sign at all — the device that read the escrow tells it again.
fn counts<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<BTreeMap<String, u32>, D::Error> {
    let serde_json::Value::Object(read) = serde_json::Value::deserialize(d)? else {
        return Ok(BTreeMap::new());
    };
    let entry = |(address, count): (String, serde_json::Value)| {
        let hex = !address.is_empty() && address.bytes().all(|b| b.is_ascii_hexdigit());
        let count = u32::try_from(count.as_u64()?).ok()?;
        hex.then_some((address, count))
    };
    Ok(read.into_iter().filter_map(entry).collect())
}

/// What the claim of an origin begins with.
const CLAIM_DOMAIN: &[u8] = b"veydan-vault-origin/1\0";

/// What `origin.bin` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// [`ORIGIN_VERSION`]; a greater one is of a later build, and this one
    /// does not write into such a vault.
    pub v: u32,
    /// A word of [`kind`].
    pub kind: String,
    /// Unix seconds: made, wrapped again or carried over.
    pub at: u64,
    /// The generation of the secret the manifest was last wrapped under.
    #[serde(default)]
    pub generation: u32,
    /// The lowest generation the vault ever lived under; never raised
    /// (third review, C1): a reset for a leak below it is `pq_reset`.
    #[serde(default)]
    pub lived: u32,
    /// One more at each new seal of the same vault (third review, C2): a
    /// device does not take an origin of a lower one than it accepted.
    #[serde(default)]
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<From>,
    /// Never emptied while the vault is the same.
    #[serde(default)]
    pub exposed: Vec<Exposed>,
    /// How many times the vault was made anew: the number of its ancestors.
    #[serde(default)]
    pub moves: u32,
    /// None in an origin no holder of the secret has sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<Seal>,
    /// Ways to the key noticed by a device that could not seal: outside
    /// the claim, for a holder to take into `exposed`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub noted: Vec<Exposed>,
    /// When an escrow of the twelve words last named this vault, unix
    /// seconds, as the device that wrote it said: outside the claim. The
    /// deletion of the vault before a re-creation waits for it
    /// (internal/cloud-recovery.md 14.3, fourth review).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escrow: Option<u64>,
    /// The twelve words whose escrow a device that moved here read as
    /// written over by a build that does not know this vault (version 1,
    /// naming a vault before this one), by the address of their escrow,
    /// each with the count of the sighting: outside the claim. While a
    /// sign stands ([`Origin::escrow_over_stands`]), `escrow` above says
    /// nothing — the escrow may name the vault before again — and the
    /// deletion of that vault waits ([`Origin::escrow_named`]). A sign
    /// stands until a lift of its address reaches its count
    /// (`escrow_over_lifted`), and never because it is absent: the origin
    /// is read, changed and put back by every device, and a write of one
    /// may take away what another added, so a device that knows a sign
    /// puts it in again (internal/cloud-recovery.md 14.3).
    #[serde(default, deserialize_with = "counts", skip_serializing_if = "BTreeMap::is_empty")]
    pub escrow_over: BTreeMap<String, u32>,
    /// How far the signs of an address are lifted, by the count: outside
    /// the claim. Written on the person's word that the device of the
    /// older build is updated or gone (the count of the sign that stood),
    /// and by the device that issues the words anew
    /// ([`ESCROW_OVER_FOR_GOOD`]); by nothing else — no time and no
    /// number of another device's Recovery Key lifts a sign. A sighting
    /// after a lift counts one more than it, and stands again. A lift is
    /// written only over a sign it reaches, and stays after it: a device
    /// that told the sign and has not looked since learns from it that
    /// the sign was lifted, and does not tell it again.
    #[serde(default, deserialize_with = "counts", skip_serializing_if = "BTreeMap::is_empty")]
    pub escrow_over_lifted: BTreeMap<String, u32>,
    /// The vault this one was started in the place of (a `born` vault of
    /// «start anew», internal/cloud-recovery.md 14.13): outside the claim.
    /// It is no ancestor — nothing was carried, and no device moves here
    /// by itself: a device bound to the vault named is told so and stays
    /// where it is until the person says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Replaced>,
}

impl Origin {
    pub fn new(kind: &str, at: u64, generation: u32) -> Origin {
        Origin {
            v: ORIGIN_VERSION,
            kind: kind.to_string(),
            at,
            generation,
            lived: generation,
            revision: 0,
            from: None,
            exposed: Vec::new(),
            moves: 0,
            seal: None,
            noted: Vec::new(),
            escrow: None,
            escrow_over: BTreeMap::new(),
            escrow_over_lifted: BTreeMap::new(),
            replaced: None,
        }
    }

    /// Whether an escrow of the twelve words names this vault, as far as
    /// the origin says: one was written, and no sign stands of one read
    /// since as written over by a build that does not know the vault.
    pub fn escrow_named(&self) -> bool {
        self.escrow.is_some() && !self.escrow_over_stands()
    }

    /// How far the signs of `address` are lifted; 0: not at all.
    pub fn escrow_over_lifted_to(&self, address: &str) -> u32 {
        self.escrow_over_lifted.get(address).copied().unwrap_or(0)
    }

    /// The count of the sign of `address`, if one stands: above the lift
    /// of that address.
    pub fn escrow_over_at(&self, address: &str) -> Option<u32> {
        self.escrow_over.get(address).copied().filter(|count| *count > self.escrow_over_lifted_to(address))
    }

    /// The signs that stand, by address.
    pub fn escrow_over_standing(&self) -> BTreeMap<String, u32> {
        let stands = |(address, count): (&String, &u32)| {
            (*count > self.escrow_over_lifted_to(address)).then(|| (address.clone(), *count))
        };
        self.escrow_over.iter().filter_map(stands).collect()
    }

    /// Whether a sign stands, of whichever words.
    pub fn escrow_over_stands(&self) -> bool {
        self.escrow_over.iter().any(|(address, count)| *count > self.escrow_over_lifted_to(address))
    }

    /// A device read the escrow at `address` as written over: the sign
    /// that stands there is the one of this sighting too; with none, a
    /// sign one above the lift goes in. Its count; none under words issued
    /// anew, of which no sign stands again.
    pub fn escrow_over_seen(&mut self, address: &str) -> Option<u32> {
        if let Some(count) = self.escrow_over_at(address) {
            return Some(count);
        }
        let count = self.escrow_over_lifted_to(address).checked_add(1)?;
        self.escrow_over.insert(address.to_string(), count);
        Some(count)
    }

    /// The sign `count` of `address` a device knows to have stood goes in
    /// again where it is missing, unless a lift reached it; whether a sign
    /// of at least that count stands now.
    pub fn escrow_over_again(&mut self, address: &str, count: u32) -> bool {
        if count <= self.escrow_over_lifted_to(address) {
            return false;
        }
        let kept = self.escrow_over.entry(address.to_string()).or_insert(count);
        *kept = (*kept).max(count);
        true
    }

    /// Lifts the signs of `address` up to `count`; a lift is never
    /// lowered, and a sign it reaches leaves the origin.
    pub fn lift_escrow_over(&mut self, address: &str, count: u32) {
        if count > self.escrow_over_lifted_to(address) {
            self.escrow_over_lifted.insert(address.to_string(), count);
        }
        if self.escrow_over.get(address).is_some_and(|sign| *sign <= self.escrow_over_lifted_to(address)) {
            self.escrow_over.remove(address);
        }
    }

    /// Takes the signs and the lifts `other` says — the origin this one
    /// is made from (the vault before it at the switch, the same vault
    /// sealed again): the greater count of each address, the lifts first.
    /// The counts of `other` are the counts of this origin from then on.
    pub fn carry_escrow_over(&mut self, other: &Origin) {
        for (address, count) in &other.escrow_over_lifted {
            self.lift_escrow_over(address, *count);
        }
        for (address, count) in &other.escrow_over {
            self.escrow_over_again(address, *count);
        }
    }

    /// Takes the signs that stand in `other` — the origin of another
    /// vault of the line, read later than this one was made — and none of
    /// its lifts: a lift of another origin counts the sightings told
    /// there, and reaches nothing told here. A sign a lift of this origin
    /// reached stays lifted.
    pub fn carry_escrow_over_signs(&mut self, other: &Origin) {
        for (address, count) in other.escrow_over_standing() {
            self.escrow_over_again(&address, count);
        }
    }

    /// Lets go of lifts above [`ESCROW_OVER_LIFTS_KEPT`]: those under
    /// which no sign stands and that `owed` does not name, by address.
    /// What it costs: a device that told a sign such a lift reached, and
    /// has not looked since, tells the sign again — the old vault waits
    /// for a word once more, and nothing is deleted by it.
    ///
    /// And an origin that would not open again ([`ORIGIN_MAX`]) lets go of
    /// every lift under which no sign stands, owed or not, before it is
    /// refused its write ([`crate::Engine::write_origin`]): the look goes
    /// on, and what a device owes stays owed with it.
    pub fn prune_escrow_over_lifts(&mut self, owed: impl Fn(&str) -> bool) {
        let mut extra = self.escrow_over_lifted.len().saturating_sub(ESCROW_OVER_LIFTS_KEPT);
        let signs = &self.escrow_over;
        if extra > 0 {
            self.escrow_over_lifted.retain(|address, _| {
                if extra > 0 && !signs.contains_key(address) && !owed(address) {
                    extra -= 1;
                    return false;
                }
                true
            });
        }
        // Too large to open again: every lift without a sign goes, one
        // `owed` names among them. So a person's word of an address whose
        // sign is not in this origin can be dropped here at 64 KiB: a
        // sighting of that address told into this origin afterwards
        // counts from 1 again, as before the word was written here.
        if !self.fits() {
            self.escrow_over_lifted.retain(|address, _| signs.contains_key(address));
        }
    }

    /// Whether the origin, written, opens again ([`ORIGIN_MAX`]).
    pub fn fits(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|plain| plain.len() <= ORIGIN_MAX)
    }

    /// Of a later build than this one.
    pub fn is_newer(&self) -> bool {
        self.v > ORIGIN_VERSION
    }

    /// Adds a way to the key, once per word; whether it was new.
    pub fn expose(&mut self, why: &str, at: u64) -> bool {
        if self.exposed.iter().any(|e| e.why == why) {
            return false;
        }
        self.exposed.push(Exposed { why: why.to_string(), at });
        true
    }

    /// Notes a way to the key outside the claim, once per word and not one
    /// the claim already has; whether it was new.
    pub fn note(&mut self, why: &str, at: u64) -> bool {
        if self.exposed.iter().chain(&self.noted).any(|e| e.why == why) {
            return false;
        }
        self.noted.push(Exposed { why: why.to_string(), at });
        true
    }

    /// The vaults this one was carried over from, the nearest first.
    pub fn ancestors(&self) -> &[String] {
        self.from.as_ref().map(|f| f.ancestors.as_slice()).unwrap_or(&[])
    }

    /// The bytes the seal is made over, for the vault `vault_id` (32 hex):
    /// the id, the kind, the move counter, the generation, the lowest
    /// generation lived under and the revision, the ancestors and the
    /// exposed words in the order of their bytes, each with its length
    /// before it. `at`, `from.carried` and `noted` are not in it.
    pub fn claim(&self, vault_id: &str) -> Result<Vec<u8>> {
        let id = |hex_id: &str| -> Result<[u8; 16]> {
            hex::decode(hex_id)
                .ok()
                .and_then(|b| <[u8; 16]>::try_from(b).ok())
                .ok_or_else(|| SyncError::Format(format!("{hex_id:?} is no id of a vault")))
        };
        let short = |text: &str| -> Result<u8> {
            u8::try_from(text.len()).map_err(|_| SyncError::Format("a word of an origin is too long".into()))
        };
        let count = |n: usize| -> Result<[u8; 2]> {
            u16::try_from(n).map(u16::to_be_bytes).map_err(|_| SyncError::Format("an origin lists too much".into()))
        };
        let mut out = CLAIM_DOMAIN.to_vec();
        out.extend_from_slice(&id(vault_id)?);
        out.push(short(&self.kind)?);
        out.extend_from_slice(self.kind.as_bytes());
        out.extend_from_slice(&self.moves.to_be_bytes());
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.extend_from_slice(&self.lived.to_be_bytes());
        out.extend_from_slice(&self.revision.to_be_bytes());
        let ancestors = self.ancestors();
        out.extend_from_slice(&count(ancestors.len())?);
        for ancestor in ancestors {
            out.extend_from_slice(&id(ancestor)?);
        }
        let mut words: Vec<&Exposed> = self.exposed.iter().collect();
        words.sort_by(|a, b| a.why.as_bytes().cmp(b.why.as_bytes()));
        out.extend_from_slice(&count(words.len())?);
        for word in words {
            out.push(short(&word.why)?);
            out.extend_from_slice(word.why.as_bytes());
            out.extend_from_slice(&word.at.to_be_bytes());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: &str = "000102030405060708090a0b0c0d0e0f";
    const O: &str = "f0e0d0c0b0a090807060504030201000";

    fn moved() -> Origin {
        let mut origin = Origin::new(kind::MOVED, 1_796_400_000, 3);
        origin.moves = 1;
        origin.from = Some(From { vault_id: O.into(), ancestors: vec![O.into()], ..From::default() });
        origin.expose("escrow_shares", 5);
        origin
    }

    #[test]
    fn the_claim_of_an_origin_is_its_id_kind_moves_generations_revision_ancestors_and_words() {
        let mut origin = moved();
        origin.lived = 2;
        origin.revision = 4;
        let claim = origin.claim(N).unwrap();
        let mut expected = b"veydan-vault-origin/1\0".to_vec();
        expected.extend_from_slice(&hex::decode(N).unwrap());
        expected.extend_from_slice(&[5]);
        expected.extend_from_slice(b"moved");
        expected.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, 2, 0, 0, 0, 4, 0, 1]);
        expected.extend_from_slice(&hex::decode(O).unwrap());
        expected.extend_from_slice(&[0, 1, 13]);
        expected.extend_from_slice(b"escrow_shares");
        expected.extend_from_slice(&5u64.to_be_bytes());
        assert_eq!(claim, expected);

        // Each of them changes it.
        let changed = |change: &dyn Fn(&mut Origin)| {
            let mut other = moved();
            other.lived = 2;
            other.revision = 4;
            change(&mut other);
            other.claim(N).unwrap()
        };
        assert_ne!(origin.claim(O).unwrap(), claim);
        assert_ne!(changed(&|o| o.kind = kind::BORN.into()), claim);
        assert_ne!(changed(&|o| o.moves = 2), claim);
        // The generation, the lowest one lived under and the revision are
        // under the seal (third review, C1 and C2).
        assert_ne!(changed(&|o| o.generation = 9), claim);
        assert_ne!(changed(&|o| o.lived = 1), claim);
        assert_ne!(changed(&|o| o.revision = 3), claim);
        assert_ne!(changed(&|o| o.from.as_mut().unwrap().ancestors.push(N.into())), claim);
        assert_ne!(changed(&|o| o.from = None), claim);
        assert_ne!(changed(&|o| o.exposed.clear()), claim);
        assert_ne!(changed(&|o| o.exposed[0].at = 6), claim);
        assert_ne!(changed(&|o| { o.expose("pq_reset", 7); }), claim);
        // What is outside it does not; the order the words were added in
        // does not either.
        assert_eq!(changed(&|o| o.at = 1), claim);
        assert_eq!(changed(&|o| { o.note("pq_reset", 7); }), claim);
        assert_eq!(changed(&|o| o.seal = Some(Seal { generation: 1, mac: "00".into() })), claim);
        assert_eq!(changed(&|o| { o.from.as_mut().unwrap().carried.insert("d".into(), 3); }), claim);
        assert_eq!(changed(&|o| o.escrow = Some(9)), claim);
        assert_eq!(changed(&|o| { o.escrow_over_seen("ab"); }), claim);
        assert_eq!(changed(&|o| o.lift_escrow_over("ab", 1)), claim);
        let (mut one, mut two) = (moved(), moved());
        one.exposed.clear();
        two.exposed.clear();
        one.expose("b", 1);
        one.expose("a", 2);
        two.expose("a", 2);
        two.expose("b", 1);
        assert_eq!(one.claim(N).unwrap(), two.claim(N).unwrap());
        // An id that is no id of a vault makes no claim.
        assert!(origin.claim("xyz").is_err());
        let mut bad = moved();
        bad.from.as_mut().unwrap().ancestors[0] = "short".into();
        assert!(bad.claim(N).is_err());
    }

    /// The sign of an escrow written over stands until a lift reaches its
    /// count, and never goes because a write lost it: it is counted, put
    /// in again by who knows it, and carried from one origin to another.
    #[test]
    fn a_sign_of_an_escrow_written_over_goes_by_its_lift_alone() {
        let mut origin = moved();
        origin.escrow = Some(8);
        // Seen, and seen again by another device: one sign.
        assert_eq!(origin.escrow_over_seen("ab"), Some(1));
        assert_eq!(origin.escrow_over_seen("ab"), Some(1));
        assert_eq!((origin.escrow_over_at("ab"), origin.escrow_over_at("cd")), (Some(1), None));
        assert!(origin.escrow_over_stands() && !origin.escrow_named());
        // A copy that lost the sign gets it again from who knows it.
        let mut lost = moved();
        assert!(lost.escrow_over_again("ab", 1));
        assert_eq!(lost.escrow_over_at("ab"), Some(1));
        // The person's word lifts that sighting; who knew it does not put
        // it in again, and a later sighting stands above the lift.
        origin.lift_escrow_over("ab", 1);
        assert!(origin.escrow_named() && origin.escrow_over.is_empty());
        assert!(!origin.escrow_over_again("ab", 1));
        assert!(!origin.escrow_over_stands());
        assert_eq!(origin.escrow_over_seen("ab"), Some(2));
        assert!(origin.escrow_over_stands());
        // A lift is never lowered.
        origin.lift_escrow_over("ab", 1);
        assert_eq!((origin.escrow_over_lifted_to("ab"), origin.escrow_over_at("ab")), (1, Some(2)));
        // The origin of the vault made anew takes the signs and the lifts
        // of the one before, whichever way round, and as often as asked.
        let mut next = moved();
        next.carry_escrow_over(&origin);
        next.carry_escrow_over(&origin);
        assert_eq!(next.escrow_over_standing(), origin.escrow_over_standing());
        assert_eq!(next.escrow_over_lifted, origin.escrow_over_lifted);
        let mut stale = moved();
        assert_eq!(stale.escrow_over_seen("ab"), Some(1));
        stale.carry_escrow_over(&origin);
        assert_eq!(stale.escrow_over_at("ab"), Some(2), "the lift of the first, the sign of the second");
        // Words issued anew: no sign of the old ones stands again.
        origin.lift_escrow_over("ab", ESCROW_OVER_FOR_GOOD);
        assert_eq!(origin.escrow_over_seen("ab"), None);
        assert!(!origin.escrow_over_again("ab", 7));
        assert!(origin.escrow_named());
        stale.carry_escrow_over(&origin);
        assert!(!stale.escrow_over_stands());
    }

    /// The fourth review of pq/recreate-fixes, m3: the lifts of another
    /// origin count what was told there. Taken later than this origin was
    /// made, only its signs that stand come over.
    #[test]
    fn the_signs_of_another_origin_come_over_without_its_lifts() {
        // `before`: a sign told, lifted by a word, told again, lifted again.
        let mut before = moved();
        before.lift_escrow_over("ab", 2);
        assert_eq!(before.escrow_over_seen("cd"), Some(1));
        // `here` was made from it earlier, and counts on its own since:
        // one word, and a sighting after it.
        let mut here = moved();
        here.lift_escrow_over("ab", 1);
        assert_eq!(here.escrow_over_seen("ab"), Some(2));
        here.carry_escrow_over_signs(&before);
        assert_eq!(here.escrow_over_at("ab"), Some(2), "a lift told elsewhere reaches nothing told here");
        assert_eq!(here.escrow_over_lifted_to("ab"), 1);
        assert_eq!(here.escrow_over_at("cd"), Some(1), "a sign that stands there stands here");
        // A sign there that a lift here reached stays lifted.
        let mut stale = moved();
        assert_eq!(stale.escrow_over_seen("ab"), Some(1));
        here.carry_escrow_over_signs(&stale);
        assert_eq!(here.escrow_over_at("ab"), Some(2));
        // The whole carry, as at the making of an origin, would have
        // lifted it.
        here.carry_escrow_over(&before);
        assert_eq!(here.escrow_over_at("ab"), None);
    }

    /// m4: lifts under which nothing stands go once there are more than
    /// the origin keeps; one a sign stands above, and one owed, stay.
    #[test]
    fn lifts_under_which_nothing_stands_go_above_the_number_kept() {
        let mut origin = moved();
        for i in 0..ESCROW_OVER_LIFTS_KEPT + 3 {
            origin.lift_escrow_over(&format!("{i:04}"), 1);
        }
        assert_eq!(origin.escrow_over_seen("0000"), Some(2));
        let all = origin.clone();
        origin.prune_escrow_over_lifts(|address| address == "0001");
        assert_eq!(origin.escrow_over_lifted.len(), ESCROW_OVER_LIFTS_KEPT);
        for kept in ["0000", "0001"] {
            assert_eq!(origin.escrow_over_lifted_to(kept), 1, "{kept}");
        }
        assert_eq!((origin.escrow_over_lifted_to("0002"), origin.escrow_over_lifted_to("0005")), (0, 1));
        assert_eq!(origin.escrow_over_at("0000"), Some(2));
        // Below the number nothing goes.
        let mut few = moved();
        few.lift_escrow_over("ab", 1);
        few.prune_escrow_over_lifts(|_| false);
        assert_eq!(few.escrow_over_lifted_to("ab"), 1);
        assert!(all.escrow_over_lifted.len() > origin.escrow_over_lifted.len());
    }

    /// The vault an origin names as the one it replaced is beside the
    /// claim (no seal changes with it), is kept through a write and a
    /// read with the manifest of the root of before, and an origin written
    /// without it reads as one that replaced nothing.
    #[test]
    fn the_vault_replaced_is_kept_beside_the_claim() {
        let mut origin = Origin::new(kind::BORN, 1_796_400_000, 3);
        let claim = origin.claim(N).unwrap();
        assert!(!String::from_utf8(serde_json::to_vec(&origin).unwrap()).unwrap().contains("replaced"));
        origin.replaced = Some(Replaced {
            vault_id: O.into(),
            root: O.into(),
            at: 1_796_400_100,
            root_before: Some("eyJ2IjoxfQ==".into()),
        });
        assert_eq!(origin.claim(N).unwrap(), claim);
        let back: Origin = serde_json::from_slice(&serde_json::to_vec(&origin).unwrap()).unwrap();
        assert_eq!(back, origin);
        // As a build that knew no manifest of before wrote it.
        let json = format!(r#"{{"v":1,"kind":"born","at":1,"generation":3,"exposed":[],"replaced":{{"vault_id":"{O}"}}}}"#);
        let read: Origin = serde_json::from_slice(json.as_bytes()).expect("the origin reads");
        let replaced = read.replaced.expect("the vault replaced");
        assert_eq!((replaced.vault_id.as_str(), replaced.root.as_str(), replaced.root_before), (O, "", None));
    }

    /// The sign as a build of this branch wrote it for a day (one object
    /// with the generation of a key) is no sign, and the origin reads.
    #[test]
    fn a_sign_in_the_shape_of_a_day_reads_as_none() {
        let json = br#"{"v":1,"kind":"moved","at":7,"generation":1,"exposed":[],"escrow":8,"escrow_over":{"address":"ab","generation":3}}"#;
        let origin: Origin = serde_json::from_slice(json).expect("the origin reads");
        assert!(origin.escrow_over.is_empty() && origin.escrow_named());
        let json = br#"{"v":1,"kind":"moved","at":7,"generation":1,"exposed":[],"escrow_over":{"ab":2},"escrow_over_lifted":{"ab":1,"cd":4294967295}}"#;
        let origin: Origin = serde_json::from_slice(json).expect("the origin reads");
        assert_eq!((origin.escrow_over_at("ab"), origin.escrow_over_lifted_to("cd")), (Some(2), ESCROW_OVER_FOR_GOOD));
        // One entry that does not read takes no other with it.
        let json = br#"{"v":1,"kind":"moved","at":7,"generation":1,"exposed":[],"escrow_over":{"ab":2,"cd":"two","ef":4294967296,"no":1,"":1,"12":3},"escrow_over_lifted":[1]}"#;
        let origin: Origin = serde_json::from_slice(json).expect("the origin reads");
        assert_eq!(origin.escrow_over, BTreeMap::from([("ab".to_string(), 2), ("12".to_string(), 3)]));
        assert!(origin.escrow_over_lifted.is_empty());
    }

    /// An origin that would not open again lets go of the lifts under
    /// which nothing stands, owed or not, and keeps its signs with theirs.
    #[test]
    fn an_origin_too_large_lets_go_of_the_lifts_without_signs() {
        let mut origin = moved();
        for i in 0..1000 {
            origin.lift_escrow_over(&format!("{i:064}"), 1);
        }
        let first = format!("{:064}", 0);
        assert_eq!(origin.escrow_over_seen(&first), Some(2));
        assert!(!origin.fits());
        origin.prune_escrow_over_lifts(|_| true);
        assert!(origin.fits());
        assert_eq!(origin.escrow_over_lifted, BTreeMap::from([(first.clone(), 1)]));
        assert_eq!(origin.escrow_over_at(&first), Some(2));
        // Signs alone that do not fit stay: the write is refused.
        for i in 0..1000 {
            origin.escrow_over_seen(&format!("{i:064}"));
        }
        origin.prune_escrow_over_lifts(|_| false);
        assert!(!origin.fits() && origin.escrow_over.len() == 1000);
    }

    #[test]
    fn an_origin_of_before_reads_without_the_seal_and_a_note_is_not_a_claim() {
        let json = br#"{"v":1,"kind":"born","at":7,"generation":1,"exposed":[]}"#;
        let mut origin: Origin = serde_json::from_slice(json).unwrap();
        assert_eq!((origin.moves, origin.seal.clone(), origin.noted.len()), (0, None, 0));
        assert!(origin.ancestors().is_empty());
        // Written back, it has no field a reader of before does not know
        // but the counter.
        let back: serde_json::Value = serde_json::to_value(&origin).unwrap();
        assert!(back.get("seal").is_none() && back.get("noted").is_none());
        assert!(back.get("escrow").is_none() && back.get("escrow_over").is_none());
        assert!(back.get("escrow_over_lifted").is_none());
        // An escrow named the vault until one was read as written over.
        assert!(!origin.escrow_named());
        origin.escrow = Some(8);
        assert!(origin.escrow_named());
        assert_eq!(origin.escrow_over_seen("ab"), Some(1));
        assert!(!origin.escrow_named());
        let back: Origin = serde_json::from_slice(&serde_json::to_vec(&origin).unwrap()).unwrap();
        assert_eq!(back, origin);
        origin.lift_escrow_over("ab", 1);
        assert!(origin.escrow_named());
        let back: Origin = serde_json::from_slice(&serde_json::to_vec(&origin).unwrap()).unwrap();
        assert_eq!(back, origin);
        assert!(origin.note("escrow_shares", 1));
        assert!(!origin.note("escrow_shares", 2));
        assert!(origin.expose("escrow_shares", 3));
        assert!(!origin.note("escrow_shares", 4), "a word of the claim is not noted again");
    }
}
