// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The statement of a set of shares (internal/cloud-recovery.md §8.5,
//! «Заявление о наборе»; cloud-api 5.1, 5.2): what the owner's device says
//! of a deal under the key of the account — the generation, `k`, `n`, the
//! hash of the commit and a fingerprint of every share at its index — so
//! that the device that asks tells the shares the owner dealt from the
//! shares anyone can forge with the same header.
//!
//! vcloud keeps the statement beside the config and hands it to the one
//! who asks. It is not trusted with it: it can withhold the statement or
//! serve an older one, and cannot make one, since the signature is of the
//! key of the account being recovered, which the asking device was given
//! by the person.
//!
//! The form. The statement is a JSON text ([`Stated`]); it travels as it
//! was signed, byte for byte, with an event of the account beside it
//! ([`SetStatement`]). The event is of the kind every signer of an
//! identity already signs (27235), with `u` = [`SET_URL`], `method` =
//! [`SET_METHOD`] and `payload` = SHA-256 of the text. A signer of an
//! identity signs such an event for an http(s) address and nothing else
//! (the app's refuses any other), so [`SET_URL`] has that form — on a name
//! under `.invalid`, which is reserved and is no server — and the method
//! is one no request has. A request is signed for the host and the path
//! it goes to, with the method of HTTP it is sent by, so no event that
//! authorises a request reads as a statement; and a server takes an event
//! only for its own address and the method of the request, so a statement
//! authorises no request.
//!
//! The fingerprint of a share is `SHA-256(label ‖ the 88 bytes)`
//! ([`fingerprint`]). It gives nothing of the share away. To one who
//! holds no share the 16 bytes `y` of a share are uniform (`k >= 2`, the
//! coefficients are random), so each fingerprint hides 128 bits at least.
//! To `k - 1` trusted people together the other shares are a function of
//! the key alone, and a fingerprint lets them test a guess of the key —
//! which the `commit` every share carries lets them do already, at the
//! same cost of 2^128. The label keeps it apart from the digest an ack, a
//! pong and a revoke name a share by (`social.rs`), which stays between
//! the owner and the person.

use secp256k1::{schnorr::Signature, Secp256k1, XOnlyPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use veydan_recovery::Share;
use veydan_shell::seams::{code, recovery_set_form, CloudError, Signer, WireEvent};

use crate::nip98::hex;
use crate::social::unhex32;

/// The version of the statement.
pub const VERSION: u8 = 1;
/// The `u` of the event of a statement: what it is signed for. An https
/// address, as the signer of the app signs no other; no server. Named by
/// the shell, where the test of the signer of the app takes it too.
pub const SET_URL: &str = veydan_shell::seams::RECOVERY_SET_URL;
/// The `method` of the event of a statement.
pub const SET_METHOD: &str = veydan_shell::seams::RECOVERY_SET_METHOD;
/// The text of a statement is no longer than this: seven fingerprints and
/// the numbers are under 800 bytes.
pub const MAX_TEXT: usize = 2048;
/// The label of a fingerprint of a share.
const SHARE_LABEL: &[u8] = b"veydan/recovery-share-fingerprint/1\0";

/// The fingerprint of `share` as the trusted person holds it.
pub fn fingerprint(share: &Share) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(SHARE_LABEL);
    hash.update(share.to_bytes().as_slice());
    hash.finalize().into()
}

/// What the owner states of a deal: the text signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stated {
    /// [`VERSION`].
    pub v: u8,
    /// The account, 64 hex.
    pub npub: String,
    pub generation: u32,
    pub k: u8,
    pub n: u8,
    /// Hex SHA-256 of the commit of the shares, as `set_hash` of the config.
    pub set_hash: String,
    /// The fingerprints of the shares, 64 hex each: the one of `index` at
    /// `index - 1`.
    pub shares: Vec<String>,
}

impl Stated {
    /// The statement of `shares`, the whole deal of one key; `None` when
    /// they are not one deal with every index once.
    pub fn of(shares: &[Share]) -> Option<Self> {
        let first = shares.first()?;
        let n = usize::from(first.n);
        if shares.len() != n {
            return None;
        }
        let mut prints = vec![String::new(); n];
        for share in shares {
            let same = share.npub == first.npub
                && share.generation == first.generation
                && share.k == first.k
                && share.n == first.n
                && share.commit() == first.commit();
            let slot = prints.get_mut(usize::from(share.index).checked_sub(1)?)?;
            if !same || !slot.is_empty() {
                return None;
            }
            *slot = hex(&fingerprint(share));
        }
        Some(Self {
            v: VERSION,
            npub: hex(&first.npub),
            generation: first.generation,
            k: first.k,
            n: first.n,
            set_hash: hex(&Sha256::digest(first.commit())),
            shares: prints,
        })
    }

    /// The text that is signed.
    pub fn text(&self) -> Result<String, CloudError> {
        serde_json::to_string(self).map_err(|e| CloudError::new(code::CRYPTO, e.to_string()))
    }
}

/// A statement as it travels: the text and the event of the account over it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetStatement {
    /// The JSON of [`Stated`], as it was signed.
    pub set: String,
    /// Kind 27235 of the account: `u` [`SET_URL`], `method` [`SET_METHOD`],
    /// `payload` the SHA-256 of `set`.
    pub event: WireEvent,
}

/// `text` signed by the identity of `signer`.
pub async fn sign(signer: &dyn Signer, text: String) -> Result<SetStatement, CloudError> {
    let payload: [u8; 32] = Sha256::digest(text.as_bytes()).into();
    let event = signer.nip98(SET_METHOD, SET_URL, Some(payload)).await?;
    Ok(SetStatement { set: text, event })
}

/// A statement whose signature is of the account: what it lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub generation: u32,
    pub k: u8,
    pub n: u8,
    /// SHA-256 of the commit of the set.
    pub set_hash: [u8; 32],
    /// The fingerprint of the share of `index` at `index - 1`.
    shares: Vec<[u8; 32]>,
}

impl Verified {
    /// Whether `share` is one the owner listed: its header is the set's
    /// and its fingerprint stands at its index.
    pub fn lists(&self, share: &Share) -> bool {
        let header = share.generation == self.generation
            && share.k == self.k
            && share.n == self.n
            && <[u8; 32]>::from(Sha256::digest(share.commit())) == self.set_hash;
        header
            && usize::from(share.index)
                .checked_sub(1)
                .and_then(|at| self.shares.get(at))
                .is_some_and(|listed| *listed == fingerprint(share))
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// `statement` checked against `npub`, the account it must be of (64
/// hex): the event is of that key and of the form of a statement, its
/// signature holds, it is over this very text, and the text is a
/// statement of that account within the bounds of a set. `Err` says why
/// not, for the journal.
pub fn verify(statement: &SetStatement, npub: &str) -> Result<Verified, &'static str> {
    let event = &statement.event;
    if statement.set.len() > MAX_TEXT {
        return Err("the text is too long");
    }
    if event.pubkey != npub || unhex32(npub).is_none() {
        return Err("the event is not of the account");
    }
    // The form is the shell's: the test of the signer of the app holds
    // the event that signer makes to the same check.
    let payload = hex(&Sha256::digest(statement.set.as_bytes()));
    recovery_set_form(event, &payload)?;
    // NIP-01: the id is the sha256 of [0, pubkey, created_at, kind, tags, content].
    let serial = serde_json::json!([
        0,
        event.pubkey,
        event.created_at,
        event.kind,
        event.tags,
        event.content
    ]);
    let id: [u8; 32] = Sha256::digest(serial.to_string().as_bytes()).into();
    if event.id != hex(&id) {
        return Err("the id of the event is not of its fields");
    }
    let key = unhex(&event.pubkey)
        .and_then(|k| XOnlyPublicKey::from_slice(&k).ok())
        .ok_or("the key is no key")?;
    let sig = unhex(&event.sig)
        .and_then(|s| Signature::from_slice(&s).ok())
        .ok_or("the signature is no signature")?;
    Secp256k1::verification_only()
        .verify_schnorr(&sig, &id, &key)
        .map_err(|_| "the signature does not hold")?;

    let stated: Stated =
        serde_json::from_str(&statement.set).map_err(|_| "the text is no statement")?;
    if stated.v != VERSION {
        return Err("a statement of another version");
    }
    if stated.npub != npub {
        return Err("the statement is of another account");
    }
    let bounds =
        2 <= stated.k && stated.k <= stated.n && stated.n <= veydan_recovery::shamir::MAX_SHARES;
    if !bounds || stated.shares.len() != usize::from(stated.n) {
        return Err("the numbers of the statement are out of bounds");
    }
    let set_hash = unhex32(&stated.set_hash).ok_or("the hash of the set is not 64 hex")?;
    let shares: Option<Vec<[u8; 32]>> = stated.shares.iter().map(|s| unhex32(s)).collect();
    let shares = shares.ok_or("a fingerprint is not 64 hex")?;
    Ok(Verified {
        generation: stated.generation,
        k: stated.k,
        n: stated.n,
        set_hash,
        shares,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FixedSigner;
    use crate::nip98::KIND_HTTP_AUTH;
    use veydan_recovery::{shamir, RecoveryKey};

    /// A deal of the fixed identity and its statement, signed.
    async fn dealt() -> (Vec<Share>, SetStatement, String) {
        let npub = FixedSigner.pubkey().await.expect("npub");
        let rk = RecoveryKey::generate().expect("rk");
        let shares = shamir::split(&rk, &unhex32(&npub).expect("hex"), 7, 2, 3).expect("split");
        let text = Stated::of(&shares).expect("one deal").text().expect("text");
        (
            shares,
            sign(&FixedSigner, text).await.expect("signed"),
            npub,
        )
    }

    #[tokio::test]
    async fn a_statement_lists_the_shares_of_its_deal_and_no_other() {
        let (shares, statement, npub) = dealt().await;
        let verified = verify(&statement, &npub).expect("verified");
        assert_eq!((verified.generation, verified.k, verified.n), (7, 2, 3));
        assert!(shares.iter().all(|s| verified.lists(s)));

        // The same key dealt again: the same header, other shares.
        let rk = RecoveryKey::generate().expect("rk");
        let owner = unhex32(&npub).expect("hex");
        let other = shamir::split(&rk, &owner, 7, 2, 3).expect("split");
        assert!(other.iter().all(|s| !verified.lists(s)));
        // A share of the deal under another index, its bytes changed: the
        // header says the set, the fingerprint does not.
        let mut bytes = *shares[0].to_bytes();
        bytes[39] = 2;
        assert!(!verified.lists(&Share::from_bytes(&bytes).expect("a share")));
        let mut bytes = *shares[0].to_bytes();
        bytes[45] ^= 1;
        assert!(!verified.lists(&Share::from_bytes(&bytes).expect("a share")));
        // Another generation of the same shares is another set.
        let mut bytes = *shares[0].to_bytes();
        bytes[36] ^= 1;
        assert!(!verified.lists(&Share::from_bytes(&bytes).expect("a share")));
    }

    #[tokio::test]
    async fn a_statement_is_of_one_whole_deal() {
        let (shares, _, _) = dealt().await;
        assert!(Stated::of(&shares[..2]).is_none(), "a share is missing");
        let twice = vec![shares[0].clone(), shares[0].clone(), shares[1].clone()];
        assert!(Stated::of(&twice).is_none(), "an index twice");
        assert!(Stated::of(&[]).is_none());
        // The fingerprint is not the digest the notes name a share by.
        let digest: [u8; 32] = Sha256::digest(shares[0].to_bytes().as_slice()).into();
        assert_ne!(fingerprint(&shares[0]), digest);
    }

    #[tokio::test]
    async fn a_statement_changed_or_of_another_key_is_refused() {
        let (_, statement, npub) = dealt().await;
        assert!(verify(&statement, &npub).is_ok());
        assert_eq!(
            verify(&statement, &"ab".repeat(32)).err(),
            Some("the event is not of the account")
        );

        // The server puts a fingerprint of its own into the text.
        let mut stated: Stated = serde_json::from_str(&statement.set).expect("json");
        stated.shares[0] = "5f".repeat(32);
        let mut changed = statement.clone();
        changed.set = stated.text().expect("text");
        assert_eq!(
            verify(&changed, &npub).err(),
            Some("the event is over another text")
        );
        // …and the hash of that text into the event.
        let payload = hex(&Sha256::digest(changed.set.as_bytes()));
        for t in changed.event.tags.iter_mut().filter(|t| t[0] == "payload") {
            t[1] = payload.clone();
        }
        assert_eq!(
            verify(&changed, &npub).err(),
            Some("the id of the event is not of its fields")
        );
        // …and the id of those fields: the signature is of the old ones.
        let e = &changed.event;
        let serial = serde_json::json!([0, e.pubkey, e.created_at, e.kind, e.tags, e.content]);
        changed.event.id = hex(&Sha256::digest(serial.to_string().as_bytes()));
        assert_eq!(
            verify(&changed, &npub).err(),
            Some("the signature does not hold")
        );

        // An event of the account that authorises a request is no statement.
        let payload: [u8; 32] = Sha256::digest(statement.set.as_bytes()).into();
        let url = "https://eu-1-media.example.com/cloud/v1/recovery/config";
        let request = FixedSigner
            .nip98("PUT", url, Some(payload))
            .await
            .expect("event");
        let as_request = SetStatement {
            set: statement.set.clone(),
            event: request,
        };
        assert_eq!(
            verify(&as_request, &npub).err(),
            Some("the event is not signed as a statement")
        );

        // The text of another account under the signature of this one.
        let mut stated: Stated = serde_json::from_str(&statement.set).expect("json");
        stated.npub = "cd".repeat(32);
        let other = sign(&FixedSigner, stated.text().expect("text"))
            .await
            .expect("signed");
        assert_eq!(
            verify(&other, &npub).err(),
            Some("the statement is of another account")
        );
        // Numbers out of the bounds of a set, a field more, a version more.
        let mut stated: Stated = serde_json::from_str(&statement.set).expect("json");
        stated.shares.pop();
        let short = sign(&FixedSigner, stated.text().expect("text"))
            .await
            .expect("signed");
        assert_eq!(
            verify(&short, &npub).err(),
            Some("the numbers of the statement are out of bounds")
        );
        let mut loose: serde_json::Value = serde_json::from_str(&statement.set).expect("json");
        loose["more"] = serde_json::json!(1);
        let more = sign(&FixedSigner, loose.to_string()).await.expect("signed");
        assert_eq!(verify(&more, &npub).err(), Some("the text is no statement"));
        let mut stated: Stated = serde_json::from_str(&statement.set).expect("json");
        stated.v = 2;
        let newer = sign(&FixedSigner, stated.text().expect("text"))
            .await
            .expect("signed");
        assert_eq!(
            verify(&newer, &npub).err(),
            Some("a statement of another version")
        );
    }

    /// `crates/recovery/golden/recovery-set-v1.json`: a statement signed
    /// once by a key made for it and thrown away, which vcloud checks too
    /// (`services/cloud`, `recovery::tests`): the two sides read one form.
    #[test]
    fn the_golden_statement_verifies() {
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../../recovery/golden/recovery-set-v1.json"))
                .expect("golden");
        let statement: SetStatement =
            serde_json::from_value(golden["statement"].clone()).expect("a statement");
        let npub = golden["npub"].as_str().expect("npub");
        let verified = verify(&statement, npub).expect("verified");
        // Made as the signer of the app makes it: for the address of a
        // statement, and with the salt the app puts into every event.
        let tags = &statement.event.tags;
        assert!(tags.contains(&vec!["u".to_string(), SET_URL.to_string()]));
        assert!(tags
            .iter()
            .any(|t| t.first().map(String::as_str) == Some("salt")));
        assert_eq!(
            u64::from(verified.generation),
            golden["generation"].as_u64().expect("generation")
        );
        assert_eq!((u64::from(verified.k), u64::from(verified.n)), (2, 3));
        let shares: Vec<Share> = golden["shares_hex"]
            .as_array()
            .expect("shares")
            .iter()
            .map(|s| {
                Share::from_bytes(&unhex(s.as_str().expect("hex")).expect("hex")).expect("a share")
            })
            .collect();
        assert!(shares.iter().all(|s| verified.lists(s)));
        assert_eq!(
            Stated::of(&shares).expect("one deal").text().expect("text"),
            statement.set
        );
        let mut changed = statement.clone();
        changed.set = changed.set.replacen("\"k\":2", "\"k\":3", 1);
        assert_eq!(
            verify(&changed, npub).err(),
            Some("the event is over another text")
        );
    }

    /// What a statement is signed for is what every signer signs for
    /// (`nip98_signs` of the shell, which the signer of the app and the
    /// fixed one of these tests both ask), and the fixed signer signs no
    /// more than that rule: a word that is no address is refused by it as
    /// by the app.
    #[tokio::test]
    async fn a_statement_is_signed_for_what_every_signer_signs() {
        use veydan_shell::seams::nip98_signs;
        assert!(nip98_signs(SET_METHOD, SET_URL).is_ok());
        for (method, url) in [
            (SET_METHOD, "veydan-recovery-set:1"),
            ("SET 1", SET_URL),
            (SET_METHOD, "https://veydan-recovery-set.invalid/1 "),
        ] {
            assert!(nip98_signs(method, url).is_err(), "{method} {url}");
            let refused = FixedSigner
                .nip98(method, url, None)
                .await
                .err()
                .map(|e| e.code);
            assert_eq!(
                refused.as_deref(),
                Some(code::BAD_REQUEST),
                "{method} {url}"
            );
            let refused = FixedSigner
                .nip98_at(method, url, None, 1)
                .await
                .err()
                .map(|e| e.code);
            assert_eq!(
                refused.as_deref(),
                Some(code::BAD_REQUEST),
                "{method} {url}"
            );
        }
    }

    /// Writes the golden file anew: `GOLDEN_OUT=<path> cargo test -p
    /// veydan-cloud --lib statement::tests::write_the_golden -- --ignored`.
    /// The key that signs is made here and dropped.
    #[test]
    #[ignore = "writes the golden file"]
    fn write_the_golden() {
        let Ok(out) = std::env::var("GOLDEN_OUT") else {
            return;
        };
        let signer = veydan_shell::seams::TempKey::generate().expect("a key");
        let npub = crate::nip98::temp_pub(&signer).expect("npub");
        let rk = RecoveryKey::generate().expect("rk");
        let shares = shamir::split(&rk, &unhex32(&npub).expect("hex"), 4, 2, 3).expect("split");
        let set = Stated::of(&shares).expect("one deal").text().expect("text");
        // The event as the signer of the app makes it (`nip98_event`):
        // `u`, `method`, a salt, `payload`.
        let payload = hex(&Sha256::digest(set.as_bytes()));
        let tags: Vec<Vec<String>> = [
            ["u", SET_URL],
            ["method", SET_METHOD],
            ["salt", "5a17c0ffee5a17c0"],
            ["payload", payload.as_str()],
        ]
        .iter()
        .map(|t| t.iter().map(|v| v.to_string()).collect())
        .collect();
        let created_at = 1_791_000_000u64;
        let serial = serde_json::json!([0, npub, created_at, KIND_HTTP_AUTH, tags, ""]);
        let id: [u8; 32] = Sha256::digest(serial.to_string().as_bytes()).into();
        let secp = Secp256k1::signing_only();
        let pair = secp256k1::Keypair::from_seckey_slice(&secp, signer.secret_bytes())
            .expect("a key of secp256k1");
        let sig = secp.sign_schnorr_with_aux_rand(&id, &pair, &[0u8; 32]);
        let event = WireEvent {
            id: hex(&id),
            pubkey: npub.clone(),
            created_at,
            kind: KIND_HTTP_AUTH,
            tags,
            content: String::new(),
            sig: hex(sig.as_ref()),
        };
        let golden = serde_json::json!({
            "about": "a statement of a set of shares (cloud-recovery.md 8.5, cloud-api 5.1): the app and vcloud verify the same one",
            "npub": npub,
            "generation": 4,
            "shares_hex": shares.iter().map(|s| hex(s.to_bytes().as_slice())).collect::<Vec<_>>(),
            "statement": SetStatement { set, event },
        });
        std::fs::write(
            out,
            serde_json::to_string_pretty(&golden).expect("json") + "\n",
        )
        .expect("written");
    }
}
