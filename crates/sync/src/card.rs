// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The card of a device (`devices/<id>/card.bin`, internal/platform-spec.md
//! 9.8, «Карточка устройства»): what the device says of the post-quantum
//! secret of its account — the generation it holds, the generation of the
//! record it knows — when it said so, its build, and the devices it
//! forgot. Sealed as the name of a device is (`name.bin`: an envelope of
//! the kind of a blob under the key of the blobs), with an ident of its
//! own. Only the device itself writes it, only in the vault it is placed
//! in, and only on an account with a secret; the carry of a vault does not
//! copy it, so a card in a successor says that its device opened that
//! vault. The log [`crate::carry::carry_left`] makes up is told by its id
//! ([`crate::carry::CARRIED_PREFIX`]) and has no card. The engines, the collection and the carry read nothing of it; a
//! build that does not know of it neither reads nor removes it.

use crate::engine::Engine;
use crate::envelope::{self, Kind};
use crate::{Result, SyncError};
use serde::{Deserialize, Serialize};

/// The name of the object under `devices/<id>/`.
pub const CARD_FILE: &str = "card.bin";
/// The version this build writes; a reader takes what it knows of any.
pub const CARD_VERSION: u32 = 1;
/// The most a card opens to.
pub const CARD_MAX: usize = 64 * 1024;
/// The most devices a card names as forgotten: the newest are kept.
pub const FORGOT_MAX: usize = 64;

/// One device a card says its device forgot, with what the vault showed of
/// it at that moment. Whether it wrote since is told against these alone,
/// each by its own clock: never one clock against another
/// (internal/platform-spec.md 9.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forgot {
    pub id: String,
    /// When, unix seconds of the clock of the device that forgot: the
    /// order of its own list, never compared with another clock.
    pub at: u64,
    /// The highest seq of the log of the forgotten device listed then: a
    /// file of its log past it is a write after the forget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The `at` of its card then (its own clock): a card with another
    /// `at` is a write after the forget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_at: Option<u64>,
    /// Its newest write then, unix seconds of the server, where the storage
    /// tells it: a later one is a write after the forget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<u64>,
}

/// What `card.bin` holds. Unknown fields are ignored by the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCard {
    pub v: u32,
    /// The generation of the secret of the account the device holds; none
    /// for a device that is to be confirmed.
    pub held: Option<u32>,
    /// The generation of the record of the account the device knows, 0
    /// for none.
    pub record: u32,
    /// When it was written, unix seconds of the clock of the device.
    pub at: u64,
    /// The product and its version.
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub forgot: Vec<Forgot>,
    /// What names the key of the secret `held` tells of: `hex sha256` of
    /// its public key, the key a record of the account carries (two
    /// devices that made a secret each under one generation hold two
    /// keys). Absent without `held`, and from a build before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_fp: Option<String>,
}

impl DeviceCard {
    /// The card a device writes of itself.
    pub fn new(
        held: Option<u32>,
        record: u32,
        at: u64,
        build: &str,
        mut forgot: Vec<Forgot>,
    ) -> Self {
        trim_forgot(&mut forgot);
        DeviceCard {
            v: CARD_VERSION,
            held,
            record,
            at,
            build: build.to_string(),
            forgot,
            held_fp: None,
        }
    }

    /// The card with the mark of the key it holds ([`Self::held_fp`]):
    /// kept only beside `held`.
    pub fn with_held_fp(mut self, held_fp: Option<String>) -> Self {
        self.held_fp = held_fp.filter(|_| self.held.is_some());
        self
    }

    /// The same card but for its time: what decides whether it is to be
    /// written again.
    pub fn same_as(&self, other: &DeviceCard) -> bool {
        DeviceCard {
            at: 0,
            ..self.clone()
        } == DeviceCard {
            at: 0,
            ..other.clone()
        }
    }
}

/// One entry for each device, the newest kept, no more than [`FORGOT_MAX`].
pub fn trim_forgot(forgot: &mut Vec<Forgot>) {
    forgot.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.id.cmp(&b.id)));
    let mut seen = std::collections::BTreeSet::new();
    forgot.retain(|f| seen.insert(f.id.clone()));
    forgot.truncate(FORGOT_MAX);
}

/// The key of the card of `device`.
pub fn card_key(device: &str) -> String {
    format!("devices/{device}/{CARD_FILE}")
}

/// Whether `key` (relative to a vault) is the card of a device.
pub fn is_card_key(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    matches!(parts.as_slice(), ["devices", id, name] if !id.is_empty() && *name == CARD_FILE)
}

pub(crate) fn card_ident(device: &str) -> String {
    format!("device-card/{device}")
}

impl Engine {
    /// Writes the card of this device in place of the one there.
    pub async fn write_device_card(&self, card: &DeviceCard) -> Result<()> {
        self.put_card(&self.device_id, card).await
    }

    pub(crate) async fn put_card(&self, device: &str, card: &DeviceCard) -> Result<()> {
        let plain = serde_json::to_vec(card)?;
        if plain.len() > CARD_MAX {
            return Err(SyncError::Format(format!(
                "a card of {} bytes is not written",
                plain.len()
            )));
        }
        let bytes = envelope::seal(
            &self.keys.blob,
            &self.vault_id,
            Kind::Blob,
            &card_ident(device),
            &plain,
        )?;
        self.storage.put(&card_key(device), &bytes).await
    }

    /// The card of `device`; none when it has none. One that does not open
    /// or does not read is an error.
    pub async fn read_device_card(&self, device: &str) -> Result<Option<DeviceCard>> {
        let Some(bytes) = self.storage.get(&card_key(device)).await? else {
            return Ok(None);
        };
        let plain = envelope::open_limited(
            &self.keys.blob,
            &self.vault_id,
            Kind::Blob,
            &card_ident(device),
            &bytes,
            CARD_MAX,
        )?;
        Ok(Some(serde_json::from_slice(&plain)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_of_a_later_build_reads_with_what_this_one_knows() {
        let json = br#"{"v":2,"held":3,"record":3,"at":10,"build":"space 9.0.0","forgot":[{"id":"a","at":5,"x":1}],"more":{"y":2}}"#;
        let card: DeviceCard = serde_json::from_slice(json).unwrap();
        assert_eq!((card.held, card.record, card.at), (Some(3), 3, 10));
        assert_eq!(
            card.forgot,
            vec![Forgot {
                id: "a".into(),
                at: 5,
                seq: None,
                card_at: None,
                written: None
            }]
        );
    }

    /// `held_fp` names the key of the secret held: written beside
    /// `held` alone, absent from the bytes without it (a card of before
    /// reads back as it was written), and a change of it is a change of
    /// the card.
    #[test]
    fn a_card_names_the_key_of_the_secret_it_holds() {
        let plain = DeviceCard::new(Some(1), 1, 10, "space", Vec::new());
        assert!(!serde_json::to_string(&plain).unwrap().contains("held_fp"));
        let named = plain.clone().with_held_fp(Some("aa".into()));
        let read: DeviceCard = serde_json::from_slice(&serde_json::to_vec(&named).unwrap()).unwrap();
        assert_eq!(read.held_fp.as_deref(), Some("aa"));
        assert!(!named.same_as(&plain), "another key under the same generation is another card");
        assert!(named.same_as(&DeviceCard { at: 99, ..named.clone() }));
        let waits = DeviceCard::new(None, 1, 10, "space", Vec::new()).with_held_fp(Some("aa".into()));
        assert_eq!(waits.held_fp, None, "no secret held: no key named");
    }

    #[test]
    fn a_card_names_each_forgotten_device_once_and_no_more_than_the_bound() {
        let mut forgot: Vec<Forgot> = (0..100)
            .map(|i| Forgot {
                id: format!("d{}", i % 80),
                at: i,
                seq: None,
                card_at: None,
                written: None,
            })
            .collect();
        trim_forgot(&mut forgot);
        assert_eq!(forgot.len(), FORGOT_MAX);
        assert_eq!(
            forgot[0],
            Forgot {
                id: "d19".into(),
                at: 99,
                seq: None,
                card_at: None,
                written: None
            },
            "the newest first"
        );
        let ids: std::collections::BTreeSet<_> = forgot.iter().map(|f| f.id.clone()).collect();
        assert_eq!(ids.len(), FORGOT_MAX);
    }

    #[test]
    fn the_key_of_a_card_is_told_from_every_other_object() {
        assert!(is_card_key("devices/abc/card.bin"));
        for key in [
            "devices/abc/name.bin",
            "devices/abc/seen",
            "devices/abc/log/00000001.bin",
            "devices/card.bin",
            "card.bin",
        ] {
            assert!(!is_card_key(key), "{key}");
        }
    }
}
