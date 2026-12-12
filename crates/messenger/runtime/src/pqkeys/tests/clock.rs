// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A time ahead of the clock is no answer (row 24 of the review of
//! 2026-12-12; `super::super::lately`): what a clock that ran ahead noted
//! of the relays — «no record», «asked» — does not stand once the clock is
//! set back, in memory as on disk.

use super::*;

#[test]
fn a_time_ahead_of_the_clock_is_not_lately() {
    assert!(lately(100, 100, 10));
    assert!(lately(90, 100, 10));
    assert!(!lately(89, 100, 10), "older than the gap");
    assert!(!lately(101, 100, 10), "ahead of the clock");
    assert!(!lately(100 + 10 * 86_400, 100, ASK_GAP_SECS));
}

/// A clock ten days ahead noted that the relays hold no record of boris
/// and that they were asked, in memory and on disk; set back, the next
/// message asks the relays again, finds the key boris published since and
/// goes hybrid. Before, the word stood for ten days and an hour, and the
/// message went under NIP-44.
#[tokio::test]
async fn a_word_noted_ahead_of_the_clock_is_no_word() {
    let asked: Arc<std::sync::Mutex<HashMap<String, usize>>> = Arc::default();
    let counter = asked.clone();
    let relay = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(Asked(counter.clone()))).await;
    let url = relay.url().await.as_str_without_trailing_slash().to_string();
    let (anna, boris) = (Keys::generate(), Keys::generate());
    let questions = || asked.lock().unwrap().get(pk(&boris).as_hex()).copied().unwrap_or(0);
    let (_dir, a) = device(&url, &anna.secret_key().to_bech32().unwrap()).await;
    friends(&a, &pk(&boris)).await;
    let kem = AccountSecret::from_bytes([5u8; 32]).kem();
    put(&url, &record(&boris, &content(kem.public_key(), 1), SystemClock.now().secs() as u64)).await;

    let ahead = now() + 10 * 86_400;
    let slot = PqKeys::lookup_slot(&pk(&boris), None);
    a.pq.none.lock().unwrap().insert(slot.clone(), ahead);
    a.pq.asked.lock().unwrap().insert(slot.clone(), ahead);
    settings::set(a.store(), &format!("{KEY_NONE}{slot}"), &ahead.to_string()).await.unwrap();
    assert_eq!(questions(), 0);

    a.dm_send_text(pk(&boris).as_hex(), "after the clock was set back", None).await.unwrap();
    assert!(questions() >= 1, "the relays were asked again");
    assert_eq!(a.pq_key_of(&pk(&boris)).await.unwrap().map(|(_, g)| g), Some(1));
    until("the wrap on the relay", || async { !wraps_on(&url, &pk(&boris)).await.is_empty() }).await;
    for e in wraps_on(&url, &pk(&boris)).await {
        assert!(messenger_giftwrap::is_hybrid(&e.content), "nothing to boris under NIP-44");
        assert_eq!(said(&boris, Some(&kem), &e).as_deref(), Some("after the clock was set back"));
    }
    a.shutdown().await;
}
