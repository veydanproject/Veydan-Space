// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The proof of the crate. The tests live inside it because the known
//! answers and the golden vectors need what no caller may give: the
//! randomness of a seal and a key in its expanded form.
//!
//! - `kat`: the known answers of NIST for ML-KEM-768 (`kat/ml-kem-768-acvp.json`).
//! - `cross`: ML-KEM-768 against AWS-LC, each side sealing to the other.
//! - `nip44`: the body and the ECDH against the official vectors of NIP-44
//!   and against the `nostr` crate.
//! - `golden`: `golden/pq-v1.json`, which changes only with a format version.
//! - `secret`, `seals`, `record`, `device`: what the crate promises, a test a sentence.
//! - `garbage`: malformed input of every parser, which may fail but never panic.

use secp256k1::{SecretKey, XOnlyPublicKey};
use sha2::{Digest, Sha256};

use crate::hybrid;
use crate::kem::KemSecret;
use crate::secret::AccountSecret;

mod cross;
mod device;
mod garbage;
mod golden;
mod kat;
mod nip44;
mod record;
mod seals;
mod safety;
mod secret;

pub(crate) fn unhex(text: &str) -> Vec<u8> {
    hex::decode(text).expect("hex")
}

pub(crate) fn unhex_n<const N: usize>(text: &str) -> [u8; N] {
    unhex(text).try_into().expect("the length of the hex")
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Bytes that look random and are the same on every run: SHA-256 of a
/// name and a counter.
pub(crate) struct Stream {
    name: &'static str,
    counter: u64,
}

impl Stream {
    pub(crate) fn new(name: &'static str) -> Self {
        Self { name, counter: 0 }
    }

    pub(crate) fn block(&mut self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"veydan-pq test stream");
        hash.update(self.name.as_bytes());
        hash.update(self.counter.to_be_bytes());
        self.counter += 1;
        hash.finalize().into()
    }

    pub(crate) fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 32);
        while out.len() < len {
            out.extend_from_slice(&self.block());
        }
        out.truncate(len);
        out
    }

    /// A number below `bound`.
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        let block = self.block();
        let mut eight = [0u8; 8];
        eight.copy_from_slice(&block[..8]);
        (u64::from_be_bytes(eight) % bound as u64) as usize
    }

    pub(crate) fn secret_key(&mut self) -> SecretKey {
        loop {
            if let Ok(key) = SecretKey::from_byte_array(&self.block()) {
                return key;
            }
        }
    }
}

/// An account: the nsec with its npub, the secret with its ML-KEM key.
pub(crate) struct Person {
    pub nsec: SecretKey,
    pub npub: XOnlyPublicKey,
    pub pqs: AccountSecret,
    pub kem: KemSecret,
}

pub(crate) fn person(name: &'static str) -> Person {
    let mut stream = Stream::new(name);
    let nsec = stream.secret_key();
    let npub = XOnlyPublicKey::from_byte_array(&hybrid::xonly_of(&nsec)).expect("a public key");
    let pqs = AccountSecret::from_bytes(stream.block());
    let kem = pqs.kem();
    Person {
        nsec,
        npub,
        pqs,
        kem,
    }
}

/// The public key of a secret key.
pub(crate) fn public_of(secret: &SecretKey) -> XOnlyPublicKey {
    XOnlyPublicKey::from_byte_array(&hybrid::xonly_of(secret)).expect("a public key")
}
