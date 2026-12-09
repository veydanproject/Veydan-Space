// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The post-quantum secret of an account (`internal/pq-plan.md` §3) as
//! version 2 of the escrow and of the device link carry it: 32 bytes and
//! the generation they belong to. The crate does nothing with the secret
//! but carry it — what is derived from it is `crates/pq`'s, and this
//! crate does not depend on it.
//!
//! ```text
//! pq = null | { gen: 1..=u32::MAX, pqs: 32 bytes }
//! ```
//!
//! `null` says the account had no such secret when the blob was written.

use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::cbor::{Decoder, Encoder, Malformed, MapReader};

pub const PQS_LEN: usize = 32;

/// The secret and its generation. A value of this type is always one the
/// formats can carry: the generation starts at 1.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct PqSecret {
    generation: u32,
    secret: [u8; PQS_LEN],
}

/// The same generation and the very same secret. Every byte of the
/// secret is looked at, whatever the first difference (as
/// `veydan_pq::PqIdentity::same_secret` compares): how long the
/// comparison takes says nothing of where two secrets part.
impl PartialEq for PqSecret {
    fn eq(&self, other: &Self) -> bool {
        let differ = self
            .secret
            .iter()
            .zip(other.secret.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        (self.generation == other.generation) & (differ == 0)
    }
}

impl Eq for PqSecret {}

impl PqSecret {
    /// `None` for generation 0, which no account has. The caller's copy of
    /// the bytes is the caller's to erase.
    pub fn new(generation: u32, secret: [u8; PQS_LEN]) -> Option<Self> {
        (generation >= 1).then_some(Self { generation, secret })
    }

    /// The generation of the secret: 1 for the first, one more with every
    /// reset.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn secret(&self) -> &[u8; PQS_LEN] {
        &self.secret
    }
}

/// The generation alone: the bytes are a secret.
impl std::fmt::Debug for PqSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqSecret")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// `null`, or the map of the secret.
pub(crate) fn encode_pq(e: &mut Encoder, pq: Option<&PqSecret>) {
    match pq {
        None => {
            e.null();
        }
        Some(pq) => encode_pq_map(e, pq),
    }
}

pub(crate) fn encode_pq_map(e: &mut Encoder, pq: &PqSecret) {
    e.map(2)
        .text("gen")
        .uint(pq.generation as u64)
        .text("pqs")
        .bytes(&pq.secret);
}

/// `null` or the map of the secret, nothing else.
pub(crate) fn decode_pq(dec: &mut Decoder<'_>) -> Result<Option<PqSecret>, Malformed> {
    if dec.null_or_map()? {
        Ok(None)
    } else {
        decode_pq_map(dec).map(Some)
    }
}

/// The map of the secret: exactly `gen` and `pqs`, in this order, the
/// generation at least 1 and within 32 bits, the secret of 32 bytes.
pub(crate) fn decode_pq_map(dec: &mut Decoder<'_>) -> Result<PqSecret, Malformed> {
    let mut m = MapReader::open(dec, 2)?;
    let generation = m.key("gen")?.u32()?;
    let secret = m.key("pqs")?.array::<PQS_LEN>()?;
    m.close()?;
    PqSecret::new(generation, secret).ok_or(Malformed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(pq: Option<&PqSecret>) -> Vec<u8> {
        let mut e = Encoder::new();
        encode_pq(&mut e, pq);
        e.finish()
    }

    fn dec(bytes: &[u8]) -> Result<Option<PqSecret>, Malformed> {
        let mut d = Decoder::new(bytes);
        let out = decode_pq(&mut d)?;
        d.end()?;
        Ok(out)
    }

    fn raw(f: impl FnOnce(&mut Encoder)) -> Vec<u8> {
        let mut e = Encoder::new();
        f(&mut e);
        e.finish()
    }

    #[test]
    fn two_secrets_are_equal_only_byte_for_byte_and_under_one_generation() {
        let a = PqSecret::new(3, [7u8; 32]).unwrap();
        assert!(a == PqSecret::new(3, [7u8; 32]).unwrap());
        assert!(a != PqSecret::new(4, [7u8; 32]).unwrap());
        for at in [0, 15, 31] {
            let mut other = [7u8; 32];
            other[at] ^= 0x80;
            assert!(a != PqSecret::new(3, other).unwrap(), "a difference in byte {at}");
        }
    }

    #[test]
    fn a_generation_starts_at_one() {
        assert!(PqSecret::new(0, [7; 32]).is_none());
        let pq = PqSecret::new(1, [7; 32]).unwrap();
        assert_eq!((pq.generation(), pq.secret()), (1, &[7u8; 32]));
        assert!(PqSecret::new(u32::MAX, [7; 32]).is_some());
        // The generation alone is printed.
        assert_eq!(format!("{pq:?}"), "PqSecret { generation: 1, .. }");
    }

    #[test]
    fn exact_bytes_and_roundtrip() {
        assert_eq!(enc(None), [0xf6]);
        assert_eq!(dec(&[0xf6]), Ok(None));
        let pq = PqSecret::new(1, [0x5a; 32]).unwrap();
        let bytes = enc(Some(&pq));
        // a2 "gen" 01 "pqs" 58 20 <32 bytes>
        let mut want = vec![
            0xa2, 0x63, b'g', b'e', b'n', 0x01, 0x63, b'p', b'q', b's', 0x58, 0x20,
        ];
        want.extend_from_slice(&[0x5a; 32]);
        assert_eq!(bytes, want);
        assert_eq!(bytes.len(), 44);
        assert_eq!(dec(&bytes), Ok(Some(pq)));
        // The largest generation: five bytes of integer, 48 in all.
        let last = PqSecret::new(u32::MAX, [0x5a; 32]).unwrap();
        let bytes = enc(Some(&last));
        assert_eq!(bytes.len(), 48);
        assert_eq!(dec(&bytes), Ok(Some(last)));
    }

    #[test]
    fn nothing_else_is_a_secret() {
        let map = |len: usize, gen: u64, pqs: &[u8]| {
            raw(|e| {
                e.map(len).text("gen").uint(gen).text("pqs").bytes(pqs);
            })
        };
        assert!(dec(&map(2, 1, &[1; 32])).is_ok());
        // Generation 0, and one past 32 bits.
        assert_eq!(dec(&map(2, 0, &[1; 32])), Err(Malformed));
        assert_eq!(dec(&map(2, u32::MAX as u64 + 1, &[1; 32])), Err(Malformed));
        // A secret of 31 and of 33 bytes, and an empty one.
        assert_eq!(dec(&map(2, 1, &[1; 31])), Err(Malformed));
        assert_eq!(dec(&map(2, 1, &[1; 33])), Err(Malformed));
        assert_eq!(dec(&map(2, 1, &[])), Err(Malformed));
        // A map of one pair or of three.
        assert_eq!(
            dec(&raw(|e| {
                e.map(1).text("gen").uint(1);
            })),
            Err(Malformed)
        );
        assert_eq!(
            dec(&raw(|e| {
                e.map(3)
                    .text("gen")
                    .uint(1)
                    .text("pqs")
                    .bytes(&[1; 32])
                    .text("x")
                    .uint(1);
            })),
            Err(Malformed)
        );
        // The keys the other way round, and a key twice.
        assert_eq!(
            dec(&raw(|e| {
                e.map(2).text("pqs").bytes(&[1; 32]).text("gen").uint(1);
            })),
            Err(Malformed)
        );
        assert_eq!(
            dec(&raw(|e| {
                e.map(2).text("gen").uint(1).text("gen").uint(1);
            })),
            Err(Malformed)
        );
        // The generation written longer than it needs, as text, the
        // secret as text.
        let mut long = vec![
            0xa2, 0x63, b'g', b'e', b'n', 0x18, 0x01, 0x63, b'p', b'q', b's', 0x58, 0x20,
        ];
        long.extend_from_slice(&[1; 32]);
        assert_eq!(dec(&long), Err(Malformed));
        assert_eq!(
            dec(&raw(|e| {
                e.map(2).text("gen").text("1").text("pqs").bytes(&[1; 32]);
            })),
            Err(Malformed)
        );
        assert_eq!(
            dec(&raw(|e| {
                e.map(2)
                    .text("gen")
                    .uint(1)
                    .text("pqs")
                    .text(&"a".repeat(32));
            })),
            Err(Malformed)
        );
        // Neither null nor a map; a trailing byte; nothing.
        assert_eq!(dec(&[0x01]), Err(Malformed));
        assert_eq!(dec(&[0xf6, 0x00]), Err(Malformed));
        assert_eq!(dec(&[]), Err(Malformed));
        // A map where the secret is required is not null.
        assert_eq!(decode_pq_map(&mut Decoder::new(&[0xf6])), Err(Malformed));
    }
}
