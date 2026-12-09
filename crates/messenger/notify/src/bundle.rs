// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The keys a push handler needs, as the app exports them.
//!
//! The app keeps its secrets behind the vault; a process a push started
//! cannot open it. So the app hands a copy of exactly what opening events
//! takes to the phone's own key store, and this is the shape of that copy.

use messenger_core::{MessengerError, Result};
use messenger_groups::{GroupKey, KeyId};
use nostr::key::Keys;
use serde::{Deserialize, Serialize};
use veydan_pq::PqIdentity;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const BUNDLE_VERSION: u32 = 1;

/// One key of one group; `key_id` is what the `k` tag of an event names.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct GroupKeyEntry {
    pub group_id: String,
    pub key_id: String,
    /// Hex of the 32 bytes.
    pub key: String,
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct KeyBundle {
    pub v: u32,
    /// Hex of the secret key.
    pub nsec: String,
    #[serde(default)]
    pub groups: Vec<GroupKeyEntry>,
    /// The keys serve calls and nothing else: a message is not opened, and
    /// a notification says only that something came, as without keys; an
    /// invitation to a call (in a push the server marked as one) rings,
    /// with no name, and the end of a call stops the ringing. The app
    /// hands such a bundle over while its notifications show no content:
    /// on a phone the ringing comes by push, and a phone that gets no
    /// keys would never ring (a computer rings in the same case,
    /// nameless, `desktop_notify`).
    ///
    /// The limit is a word to the handler, not a narrower key: the
    /// invitation is a gift wrap to the identity, which only the
    /// identity's key opens, so the bundle holds the same `nsec` as a
    /// full one and could open every message. That is why a PIN on the
    /// app gives the handler no bundle at all, this one included
    /// (`Lock::enabled()`, internal/platform-spec.md: the keys are not
    /// handed to the background process), and a phone under a PIN rings
    /// for no push; the app shows the missed call when it is unlocked.
    #[serde(default)]
    #[zeroize(skip)]
    pub calls_only: bool,
    /// Hex of the secret of the push key of the device: what opens a push
    /// of a private server, sealed to it and carried by the gateway
    /// (internal/messenger-wire.md, «Push через шлюз»). It opens nothing
    /// else. Absent while the device registered at no private server, and
    /// in a bundle written before the gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_key: Option<String>,
    /// Hex of the post-quantum secret of the account with its generation,
    /// the 37 bytes of the app's `identity.pq` (`PqIdentity::to_stored`,
    /// internal/messenger-wire.md §2a, «Секрет на устройстве»): with the
    /// `nsec`, what opens a hybrid wrap. In a bundle for calls alone too,
    /// since an invitation is such a wrap. Absent while the account has no
    /// secret on this device, and in a bundle written before it; a reader
    /// from before skips it (no field of the bundle is refused for being
    /// unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<String>,
    /// The secrets of the account this device held before `pq`, the latest
    /// first: hex of 37 bytes each, in the form of `pq`
    /// (`IdentityService::pq_earlier`, decision D21 of
    /// internal/pq-plan.md). With the `nsec`, they open a hybrid wrap that
    /// was sealed to the key of an earlier generation and was still on its
    /// way when the secret changed — without them the push of such a wrap
    /// would say nothing. Nothing is ever sealed to them. Absent when
    /// there is none, and in a bundle written before the field; a reader
    /// from before skips it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pq_prev: Vec<String>,
    /// What the app knew of this device when it wrote the bundle, for the
    /// one question the handler cannot answer itself: is a hybrid wrap to
    /// me that no key here opens a message that waits for the secret, or
    /// nothing at all? Anyone can publish such a wrap, and the push server
    /// forwards it by its kind and tags alone.
    ///
    /// - [`PQ_STATE_WAIT`]: the device is to be confirmed (the account has
    ///   a key and this device holds no secret of it, or an older one):
    ///   the wrap is told as something that came, whatever secret the
    ///   bundle carries;
    /// - absent: read by the secret alone. A bundle without one (a device
    ///   that holds none, a bundle written before the secret was) tells
    ///   the wrap as something that came; one with a secret — the device
    ///   holds the secret of its account as far as the app knew — tells
    ///   nothing of a wrap its keys, the current and the earlier, do not
    ///   open.
    ///
    /// A word this build does not know is read as absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_state: Option<String>,
}

/// [`KeyBundle::pq_state`]: the device is to be confirmed.
pub const PQ_STATE_WAIT: &str = "wait";

impl KeyBundle {
    pub fn new(keys: &Keys, groups: Vec<GroupKeyEntry>) -> Self {
        Self {
            v: BUNDLE_VERSION,
            nsec: keys.secret_key().to_secret_hex(),
            groups,
            calls_only: false,
            push_key: None,
            pq: None,
            pq_prev: Vec::new(),
            pq_state: None,
        }
    }

    /// The identity's key alone, for calls alone (see `calls_only`): no
    /// keys of groups, since nothing of a group is opened with it. Never
    /// under a PIN: the key inside is the identity's whole key.
    pub fn for_calls_only(keys: &Keys) -> Self {
        Self {
            v: BUNDLE_VERSION,
            nsec: keys.secret_key().to_secret_hex(),
            groups: Vec::new(),
            calls_only: true,
            push_key: None,
            pq: None,
            pq_prev: Vec::new(),
            pq_state: None,
        }
    }

    /// The same bundle, with the push key of the device to open sealed
    /// pushes with.
    pub fn with_push_key(mut self, push_key: Option<&Keys>) -> Self {
        self.push_key = push_key.map(|k| k.secret_key().to_secret_hex());
        self
    }

    /// The same bundle, with the post-quantum secret of the account.
    pub fn with_pq(mut self, pq: Option<&PqIdentity>) -> Self {
        self.pq = pq.map(|pq| hex::encode(&pq.to_stored()[..]));
        self
    }

    /// The same bundle, with the secrets the one of [`Self::with_pq`]
    /// replaced on this device, the latest first, to open with after it.
    pub fn with_pq_earlier(mut self, earlier: &[PqIdentity]) -> Self {
        self.pq_prev = earlier.iter().map(|pq| hex::encode(&pq.to_stored()[..])).collect();
        self
    }

    /// The same bundle, with what the app knows of this device
    /// ([`Self::pq_state`]): [`PQ_STATE_WAIT`], or nothing.
    pub fn with_pq_state(mut self, word: Option<&str>) -> Self {
        self.pq_state = word.map(str::to_string);
        self
    }

    /// Whether a hybrid wrap to me that no key of this bundle opens is
    /// one that waits for the secret of the account — told as something
    /// that came — and not nothing ([`Self::pq_state`]). `holds`: whether
    /// the bundle gave a secret to open with.
    pub fn sealed_waits(&self, holds: bool) -> bool {
        !holds || self.pq_state.as_deref() == Some(PQ_STATE_WAIT)
    }

    /// The earlier secrets the bundle carries that read, in its order. One
    /// that does not read is no secret, never an error: a wrap is opened
    /// with the rest.
    pub fn pq_earlier(&self) -> Vec<PqIdentity> {
        self.pq_prev
            .iter()
            .filter_map(|text| {
                let bytes = Zeroizing::new(hex::decode(text).ok()?);
                PqIdentity::from_stored(&bytes).ok()
            })
            .collect()
    }

    /// Everything of the bundle a hybrid wrap opens with
    /// (`messenger_giftwrap::Held`): the key of the secret and those of
    /// the earlier ones. `None` without a secret; one that does not read
    /// is an error, as [`Self::pq`] tells it.
    pub fn held(&self) -> Result<Option<messenger_giftwrap::Held>> {
        let Some(pq) = self.pq()? else { return Ok(None) };
        let earlier = self.pq_earlier().iter().map(|e| (e.secret.kem(), e.generation)).collect();
        Ok(Some(messenger_giftwrap::Held::with_earlier(pq.secret.kem(), pq.generation, earlier)))
    }

    /// The post-quantum secret of the account, for opening a hybrid wrap:
    /// `None` when the bundle carries none, an error when what it carries
    /// does not read (naming no byte of it).
    pub fn pq(&self) -> Result<Option<PqIdentity>> {
        let Some(text) = self.pq.as_deref() else { return Ok(None) };
        let corrupt = || MessengerError::Invalid("key bundle: pq".into());
        let bytes = Zeroizing::new(hex::decode(text).map_err(|_| corrupt())?);
        PqIdentity::from_stored(&bytes).map(Some).map_err(|_| corrupt())
    }

    /// The push key of the device, when the bundle has one that reads.
    pub fn push_keys(&self) -> Option<Keys> {
        self.push_key.as_deref().and_then(|hex| Keys::parse(hex).ok())
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let b: Self = serde_json::from_slice(bytes).map_err(|e| MessengerError::Invalid(format!("key bundle: {e}")))?;
        if b.v == 0 || b.v > BUNDLE_VERSION {
            return Err(MessengerError::Invalid(format!("key bundle v{} unsupported", b.v)));
        }
        Ok(b)
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a bundle is always serializable")
    }

    pub fn keys(&self) -> Result<Keys> {
        Keys::parse(&self.nsec).map_err(|_| MessengerError::Invalid("key bundle: secret key".into()))
    }

    pub fn group_key(&self, group_id: &str, key_id: &str) -> Option<GroupKey> {
        self.groups
            .iter()
            .find(|g| g.group_id == group_id && g.key_id == key_id)
            .and_then(|g| hex::decode(&g.key).ok())
            .and_then(|bytes| GroupKey::from_bytes(&bytes).ok())
            // The id of a key is derived from it: a bundle that says otherwise is not trusted.
            .filter(|k| k.id() == KeyId(key_id.to_string()))
    }
}

impl GroupKeyEntry {
    pub fn of(group_id: &str, key: &GroupKey) -> Self {
        Self { group_id: group_id.to_string(), key_id: key.id().0, key: hex::encode(key.as_bytes()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_key_lookup() {
        let keys = Keys::generate();
        let gk = GroupKey::generate().unwrap();
        let bundle = KeyBundle::new(&keys, vec![GroupKeyEntry::of("g1", &gk)]);
        let again = KeyBundle::from_json(&bundle.to_json()).unwrap();
        assert_eq!(again.keys().unwrap().public_key(), keys.public_key());
        assert!(again.group_key("g1", &gk.id().0).is_some());
        assert!(again.group_key("g2", &gk.id().0).is_none());
        assert!(again.group_key("g1", "0000").is_none());
    }

    #[test]
    fn a_key_under_a_wrong_id_is_not_used() {
        let keys = Keys::generate();
        let gk = GroupKey::generate().unwrap();
        let mut entry = GroupKeyEntry::of("g1", &gk);
        entry.key_id = "ffffffffffffffffffffffffffffffff".into();
        let bundle = KeyBundle::new(&keys, vec![entry]);
        assert!(bundle.group_key("g1", "ffffffffffffffffffffffffffffffff").is_none());
    }

    /// A bundle for calls alone says so, and one written before the word
    /// existed reads as a full one.
    #[test]
    fn a_bundle_for_calls_alone_says_so() {
        let keys = Keys::generate();
        let bundle = KeyBundle::for_calls_only(&keys);
        assert!(bundle.calls_only);
        assert!(bundle.groups.is_empty());
        assert!(KeyBundle::from_json(&bundle.to_json()).unwrap().calls_only);
        let full = KeyBundle::new(&keys, vec![]);
        assert!(!full.calls_only);
        let old = serde_json::json!({ "v": 1, "nsec": keys.secret_key().to_secret_hex(), "groups": [] });
        assert!(!KeyBundle::from_json(old.to_string().as_bytes()).unwrap().calls_only);
    }

    #[test]
    fn versions_from_the_future_are_refused() {
        let keys = Keys::generate();
        let mut bundle = KeyBundle::new(&keys, vec![]);
        bundle.v = BUNDLE_VERSION + 1;
        assert!(KeyBundle::from_json(&bundle.to_json()).is_err());
    }

    fn pq(byte: u8, generation: u32) -> PqIdentity {
        PqIdentity { secret: veydan_pq::AccountSecret::from_bytes([byte; 32]), generation }
    }

    /// The post-quantum secret rides in both kinds of bundle and reads back
    /// as it went in.
    #[test]
    fn a_bundle_carries_the_post_quantum_secret_when_it_is_given() {
        let keys = Keys::generate();
        for bundle in [KeyBundle::new(&keys, vec![]), KeyBundle::for_calls_only(&keys)] {
            let bundle = bundle.with_pq(Some(&pq(4, 3)));
            let json = String::from_utf8(bundle.to_json()).unwrap();
            assert!(json.contains(&format!("\"pq\":\"0100000003{}\"", "04".repeat(32))), "{json}");
            let back = KeyBundle::from_json(json.as_bytes()).unwrap().pq().unwrap().unwrap();
            assert_eq!(back.generation, 3);
            assert_eq!(&back.secret.to_bytes()[..], &[4u8; 32]);
        }
    }

    #[test]
    fn a_bundle_without_the_secret_has_no_field_and_reads_none() {
        let keys = Keys::generate();
        let bundle = KeyBundle::new(&keys, vec![]).with_pq(None);
        let json = String::from_utf8(bundle.to_json()).unwrap();
        assert!(!json.contains("\"pq\""), "{json}");
        assert!(KeyBundle::from_json(json.as_bytes()).unwrap().pq().unwrap().is_none());
    }

    /// The word of the app about the device (`pq_state`) rides in both
    /// kinds of bundle, is absent when the app says nothing, and decides
    /// with the secret whether a hybrid wrap nothing opens is told: with
    /// «wait» always, without a secret always, with a secret and no word
    /// (or one this build does not know) never.
    #[test]
    fn the_word_about_the_device_says_whether_a_wrap_nothing_opens_waits_for_the_secret() {
        let keys = Keys::generate();
        for bundle in [KeyBundle::new(&keys, vec![]), KeyBundle::for_calls_only(&keys)] {
            let silent = String::from_utf8(bundle.clone().to_json()).unwrap();
            assert!(!silent.contains("pq_state"), "{silent}");
            let read = KeyBundle::from_json(silent.as_bytes()).unwrap();
            assert_eq!(read.pq_state, None);
            assert!(read.sealed_waits(false), "no secret: something came");
            assert!(!read.sealed_waits(true), "the secret of the account, and it opened nothing: nothing");

            let json = String::from_utf8(bundle.clone().with_pq_state(Some(PQ_STATE_WAIT)).to_json()).unwrap();
            assert!(json.contains("\"pq_state\":\"wait\""), "{json}");
            let read = KeyBundle::from_json(json.as_bytes()).unwrap();
            assert!(read.sealed_waits(true) && read.sealed_waits(false), "a device to be confirmed: something came");

            let later = KeyBundle::from_json(&bundle.with_pq_state(Some("later")).to_json()).unwrap();
            assert!(later.sealed_waits(false) && !later.sealed_waits(true), "a word not known is no word");
        }
    }

    /// A bundle the app stored before this field reads as before, with no
    /// secret; one that carries the field is read by the shape of the
    /// bundle before it (no unknown field refused), which keeps its keys.
    #[test]
    fn an_old_bundle_reads_without_the_secret_and_an_old_reader_skips_it() {
        let keys = Keys::generate();
        let old = serde_json::json!({ "v": 1, "nsec": keys.secret_key().to_secret_hex(), "groups": [], "calls_only": false });
        let read = KeyBundle::from_json(old.to_string().as_bytes()).unwrap();
        assert!(read.pq().unwrap().is_none());
        assert_eq!(read.keys().unwrap().public_key(), keys.public_key());

        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct BeforeThePq {
            v: u32,
            nsec: String,
            #[serde(default)]
            groups: Vec<GroupKeyEntry>,
            #[serde(default)]
            calls_only: bool,
            #[serde(default)]
            push_key: Option<String>,
        }
        let new = KeyBundle::new(&keys, vec![]).with_pq(Some(&pq(1, 1))).to_json();
        let before: BeforeThePq = serde_json::from_slice(&new).unwrap();
        assert_eq!(before.nsec, keys.secret_key().to_secret_hex());
    }

    /// Decision D21: the earlier secrets ride beside the secret, in both
    /// kinds of bundle; a reader from before skips the field, and one that
    /// does not read is no secret.
    #[test]
    fn a_bundle_carries_the_earlier_secrets_and_an_old_reader_skips_them() {
        let keys = Keys::generate();
        for bundle in [KeyBundle::new(&keys, vec![]), KeyBundle::for_calls_only(&keys)] {
            let plain = String::from_utf8(bundle.clone().with_pq(Some(&pq(4, 3))).to_json()).unwrap();
            assert!(!plain.contains("pq_prev"), "{plain}");
            let bundle = bundle.with_pq(Some(&pq(4, 3))).with_pq_earlier(&[pq(2, 2), pq(1, 1)]);
            let json = String::from_utf8(bundle.to_json()).unwrap();
            assert!(json.contains(&format!("\"pq_prev\":[\"0100000002{}\",\"0100000001{}\"]", "02".repeat(32), "01".repeat(32))), "{json}");
            let back = KeyBundle::from_json(json.as_bytes()).unwrap();
            assert_eq!(back.pq_earlier().iter().map(|e| (e.generation, e.secret.to_bytes()[0])).collect::<Vec<_>>(), vec![(2, 2), (1, 1)]);
            let held = back.held().unwrap().unwrap();
            assert_eq!(held.earlier.len(), 2);
            assert_eq!(held.kem.public_key(), pq(4, 3).secret.kem().public_key());
            assert_eq!(held.earlier[0].public_key(), pq(2, 2).secret.kem().public_key());

            #[derive(Deserialize)]
            #[allow(dead_code)]
            struct BeforeTheEarlier {
                v: u32,
                nsec: String,
                #[serde(default)]
                pq: Option<String>,
            }
            let before: BeforeTheEarlier = serde_json::from_slice(json.as_bytes()).unwrap();
            assert_eq!(before.pq.as_deref(), Some(format!("0100000003{}", "04".repeat(32)).as_str()));
        }
        let mut bent = KeyBundle::new(&keys, vec![]).with_pq(Some(&pq(4, 3)));
        bent.pq_prev = vec!["zz".into(), format!("0100000002{}", "02".repeat(32)), "01".into()];
        assert_eq!(bent.pq_earlier().iter().map(|e| e.generation).collect::<Vec<_>>(), vec![2]);
        assert_eq!(bent.held().unwrap().unwrap().earlier.len(), 1);
        // Without the secret itself nothing is held, whatever came before it.
        let mut none = KeyBundle::new(&keys, vec![]).with_pq_earlier(&[pq(1, 1)]);
        assert!(none.held().unwrap().is_none());
        none.pq = Some("zz".into());
        assert!(none.held().is_err());
    }

    #[test]
    fn a_secret_in_the_bundle_that_does_not_read_is_an_error_naming_no_byte() {
        let keys = Keys::generate();
        for bad in ["zz", "01000000", &"00".repeat(37), &format!("0100000000{}", "05".repeat(32))] {
            let mut bundle = KeyBundle::new(&keys, vec![]);
            bundle.pq = Some(bad.to_string());
            let e = bundle.pq().unwrap_err();
            assert_eq!(e.to_string(), "invalid input: key bundle: pq");
        }
    }

}
