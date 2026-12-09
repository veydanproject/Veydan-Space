// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What the messenger gives the keeper of the sync vault and takes from it
//! (`crate::pqaccount`, task 5а of internal/pq-plan.md;
//! internal/cloud-recovery.md, section 14): the keys of the passphrase v2,
//! an answer of the relays told from their silence, the note of the vault
//! and the mark of a chat, which speaks of the messages alone.

use super::*;
use crate::pqaccount::{mark_of, PqMark, PqVault};
use veydan_pq::Label;

fn vault(kind: &str, closed: bool, exposed: &[&str]) -> PqVault {
    PqVault { vault: kind.into(), closed, exposed: exposed.iter().map(|w| w.to_string()).collect(), bound: true, moved_at: 0 }
}

/// A note kept before `bound` was written is of a bound device: missing
/// never means «left».
#[test]
fn a_kept_note_without_bound_is_of_a_bound_device() {
    let kept: PqVault = serde_json::from_str(r#"{"vault":"v1","closed":false,"exposed":["passphrase_v1"]}"#).unwrap();
    assert_eq!(kept, vault("v1", false, &["passphrase_v1"]));
}

/// The rule of the mark: the way of the messages alone, and its JSON.
#[test]
fn the_mark_is_the_way_of_the_messages() {
    assert_eq!(mark_of(true), PqMark { protected: true, shown: true, peer_classical: false });
    assert_eq!(mark_of(false), PqMark { protected: false, shown: false, peer_classical: false });
    assert_eq!(serde_json::to_value(mark_of(true)).unwrap(), serde_json::json!({"protected": true, "shown": true}));
}

/// The label `vault/1` of the secret of `crates/recovery/golden/vault-pass-v2.json`
/// is the `k_pq` of that file: the two crates derive one passphrase.
#[test]
fn the_vault_label_is_the_k_pq_of_the_golden_file() {
    let mut pqs = [0u8; 32];
    for (i, b) in pqs.iter_mut().enumerate() {
        *b = 0x50 + i as u8;
    }
    let key = AccountSecret::from_bytes(pqs).derive(Label::Vault);
    assert_eq!(hex::encode(*key), "03a5e789f9cc91d60bad4bc3aaa7ad9f08074dc2dceb023cd7c3d0342ea71d63");
}

/// An account without the protection answers at once and with nothing,
/// relays or no relays: its vault goes by the passphrase of before.
#[tokio::test]
async fn an_account_without_the_secret_has_no_vault_keys_and_asks_no_relay() {
    // No relay is within reach of this runtime: an answer that needed one
    // would be an error, as the look below shows.
    let (_dir, rt) = offline().await;
    let keys = rt.pq_vault_keys().await.unwrap();
    assert!(keys.current.is_none() && keys.earlier.is_empty());
    // Asked on purpose, the silence of the relays is told as silence.
    let (state, answered) = rt.pq_look_answered().await.unwrap();
    assert_eq!((state, answered), (PqState::Off, false));
    rt.shutdown().await;
}

/// «No record» is an answer about the account only when the whole home set
/// of the device gave it: one relay that answers while another relay of
/// the home set is out of reach does not lift the mark of a vault joined
/// on silence (seventh review, F11). A record it gives always counts.
#[tokio::test]
async fn one_relay_of_the_home_set_is_no_answer_of_the_account() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me = Keys::generate();
    let nsec = me.secret_key().to_bech32().unwrap();
    let (_b_dir, b) = device(&url, &nsec).await;
    assert_eq!(b.pq_look_answered().await.unwrap(), (PqState::Off, true));
    // A second relay of the home set, out of reach.
    let row = messenger_store::relays::RelayUpsert {
        url: "ws://127.0.0.1:9".into(),
        relay_id: None,
        source: messenger_store::relays::SOURCE_USER.into(),
        regions: vec![],
        read: true,
        write: true,
        enabled: true,
        auth_type: None,
        auth_secret: None,
        server_id: None,
    };
    messenger_store::relays::upsert(b.store(), &row, true).await.unwrap();
    assert_eq!(b.pq_look_answered().await.unwrap(), (PqState::Off, false), "one relay of two is no answer");
    // A record the reachable relay gives counts.
    let (_a_dir, a) = device(&url, &nsec).await;
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    assert_eq!(b.pq_look_answered().await.unwrap(), (PqState::NeedsConfirm { record_gen: 1 }, true));
    a.shutdown().await;
    b.shutdown().await;
}

/// The keys come of the secret the device rightfully holds: a holder has
/// the key of its generation, a device to be confirmed has none, and a
/// reset changes the key with the generation.
#[tokio::test]
async fn vault_keys_come_of_the_secret_held() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me = Keys::generate();
    let nsec = me.secret_key().to_bech32().unwrap();
    let (_a_dir, a) = device(&url, &nsec).await;
    assert!(a.pq_vault_keys().await.unwrap().current.is_none());
    assert_eq!(a.pq_look_answered().await.unwrap(), (PqState::Off, true));

    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    let held = a.identity().pq().await.unwrap().unwrap();
    let keys = a.pq_vault_keys().await.unwrap();
    let current = keys.current.unwrap();
    assert_eq!(current.generation, 1);
    assert_eq!(*current.key(), *held.secret.derive(Label::Vault));
    assert!(keys.earlier.is_empty(), "no secret of before yet");
    assert_eq!(keys.leak_before, None);

    // Another device of the account: it learns of the record and is to be
    // confirmed; it has no key of the vault.
    let (_b_dir, b) = device(&url, &nsec).await;
    let (state, answered) = b.pq_look_answered().await.unwrap();
    assert_eq!((state, answered), (PqState::NeedsConfirm { record_gen: 1 }, true));
    assert!(b.pq_vault_keys().await.unwrap().current.is_none());

    // Made anew: the key of the vault is of the new generation.
    assert_eq!(a.pq_reset_account(crate::pqaccount::RESET_WORD).await.unwrap().state, PqState::Ready);
    let keys = a.pq_vault_keys().await.unwrap();
    let after = keys.current.unwrap();
    assert_eq!(after.generation, 2);
    assert_ne!(*after.key(), *current.key());
    // The secret of before is kept for opening (decision D21): a vault no
    // holder wrapped again since opens with it (seventh review, S3).
    let earlier: Vec<(u32, [u8; 32])> = keys.earlier.iter().map(|k| (k.generation, *k.key())).collect();
    assert_eq!(earlier, vec![(1, *current.key())]);
    // A reset without a reason is one for a leak, and is remembered by its
    // generation; one for a lost secret leaves no trace and takes none back.
    assert_eq!(a.pq_vault_keys().await.unwrap().leak_before, Some(2));
    let lost = crate::pqaccount::PqResetReason::of(Some("lost"));
    assert_eq!(a.pq_reset_account_for(crate::pqaccount::RESET_WORD, lost).await.unwrap().state, PqState::Ready);
    let keys = a.pq_vault_keys().await.unwrap();
    assert_eq!((keys.current.unwrap().generation, keys.leak_before), (3, Some(2)));
    assert_eq!(crate::pqaccount::PqResetReason::of(None), crate::pqaccount::PqResetReason::Leak);
    assert_eq!(crate::pqaccount::PqResetReason::of(Some("anything")), crate::pqaccount::PqResetReason::Leak);
    for rt in [&a, &b] {
        rt.shutdown().await;
    }
}

/// The mark of a protected chat speaks of the messages alone (the owner's
/// word, 2026-12-06): shown whatever the sync vault is — none told (a
/// device without sync), one under the passphrase of before, one with
/// another way to its key. The vault is warned of in the sync settings
/// (`VaultStatus::warning` of the module that keeps it), not by a mark
/// hidden on every chat.
#[tokio::test]
async fn a_protected_chat_is_marked_whatever_the_vault() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me = Keys::generate();
    let (_dir, a) = device(&url, &me.secret_key().to_bech32().unwrap()).await;
    let mine = pk(&me);
    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    assert!(a.pq_chat_mark(&mine).await.unwrap().shown, "nothing told: a device without sync");
    for v in [
        vault("unknown", false, &[]),
        vault("v1", false, &["passphrase_v1"]),
        vault("rewrapped", false, &["rewrapped_only"]),
        vault("v2", false, &["escrow_shares"]),
        vault("v2", true, &[]),
    ] {
        a.pq_vault_noted(&v).await.unwrap();
        let mark = a.pq_chat_mark(&mine).await.unwrap();
        assert!(mark.protected && mark.shown, "{v:?}");
    }
    a.shutdown().await;
}

/// The note of the vault reaches the status.
#[tokio::test]
async fn the_note_of_the_vault_reaches_the_status_and_the_mark() {
    let relay = messenger_testkit::local_relay().await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let me = Keys::generate();
    let (_dir, a) = device(&url, &me.secret_key().to_bech32().unwrap()).await;
    let mine = pk(&me);
    assert_eq!(a.pq_status().await.unwrap().vault, None);
    // Not protected: no mark.
    assert_eq!(a.pq_chat_mark(&mine).await.unwrap(), PqMark { protected: false, shown: false, peer_classical: false });

    assert_eq!(a.pq_enable().await.unwrap().state, PqState::Ready);
    assert!(a.pq_chat_protected(&mine).await.unwrap());

    let v1 = vault("v1", false, &["passphrase_v1"]);
    a.pq_vault_noted(&v1).await.unwrap();
    assert_eq!(a.pq_status().await.unwrap().vault, Some(v1));

    a.pq_vault_noted(&vault("v2", true, &[])).await.unwrap();
    assert_eq!(a.pq_chat_mark(&mine).await.unwrap(), PqMark { protected: true, shown: true, peer_classical: false });
    let json = serde_json::to_value(a.pq_status().await.unwrap()).unwrap();
    assert_eq!(json["vault"], serde_json::json!({"vault": "v2", "closed": true, "exposed": [], "bound": true, "moved_at": 0}));
    a.shutdown().await;
}
