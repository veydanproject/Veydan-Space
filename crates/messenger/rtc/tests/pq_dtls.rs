// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The post-quantum hybrid group X25519MLKEM768 in the DTLS handshake of a
// 1:1 call (vendor/webrtc-sys/PATCH.md, section 5). Every factory offers it
// first; one made while VEYDAN_WEBRTC_DTLS_PQC=0 is in the environment does
// not, as an app of an older version. What each handshake agreed on is
// read through `Session::dtls` and the trait of the core. The variable is
// read when a factory is made, so the tests of this file make their engines
// one at a time.

mod common;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use common::*;
use messenger_calls::engine::{ConnectionState, Media, MediaEngine, RelayPolicy, SdpKind, SessionEvent as CoreEvent};
use messenger_rtc::{AudioMode, AudioProcessing, Dtls, Engine, RtcEngine, SessionConfig, DTLS_13, X25519, X25519_MLKEM768};

const WAIT: Duration = Duration::from_secs(30);

fn serial() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// An engine as the apps make it (`pqc`), or one with the way out taken,
/// as an app of today without the hybrid.
fn engine_with(pqc: bool) -> Engine {
    // The tests of this file hold `serial()` while they make engines;
    // nothing else of the process reads the variable then.
    if pqc {
        std::env::remove_var("VEYDAN_WEBRTC_DTLS_PQC");
    } else {
        std::env::set_var("VEYDAN_WEBRTC_DTLS_PQC", "0");
    }
    let engine = Engine::new(AudioMode::Pushed(AudioProcessing::NONE)).expect("engine");
    std::env::remove_var("VEYDAN_WEBRTC_DTLS_PQC");
    engine
}

/// A pair of `a` (offerer) and `b` (answerer), connected, with what the
/// DTLS of each agreed on.
async fn connect(ea: &Engine, eb: &Engine) -> (Side, Side, Dtls, Dtls) {
    let a = Arc::new(ea.session(SessionConfig::default()).expect("a"));
    let b = Arc::new(eb.session(SessionConfig::default()).expect("b"));
    let mut sa = wire(a.clone(), b.clone());
    let mut sb = wire(b, a);
    negotiate(&sa, &sb, false).await;
    wait_connected(&mut sa, WAIT).await;
    wait_connected(&mut sb, WAIT).await;
    let da = dtls_of(&sa, "a").await;
    let db = dtls_of(&sb, "b").await;
    eprintln!("a: {da:?} {:?}; b: {db:?} {:?}", da.group_name(), db.group_name());
    // The handshake of one transport, seen from its two ends.
    assert_eq!((da.version, da.cipher_suite, da.group), (db.version, db.cipher_suite, db.group));
    assert_ne!(da.client, db.client, "one end is the DTLS client, the other the server");
    (sa, sb, da, db)
}

/// What the DTLS of `side` agreed on. The state of the connection and the
/// stats of its transport come by two ways of libwebrtc: the end that sees
/// itself connected may not yet have the TLS version in the stats of its
/// transport (`Session::dtls` is `None` until then; the answerer under a
/// loaded CI host, 2026-12-09). Asked again until it is there, `WAIT` at most.
async fn dtls_of(side: &Side, name: &str) -> Dtls {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(dtls) = side.session.dtls().await.unwrap_or_else(|e| panic!("stats {name}: {e}")) {
            return dtls;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("the DTLS of {name} is not known {WAIT:?} after it connected");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The tone crosses both ways, so the keys of the handshake are those
/// SRTP uses.
async fn sound_crosses(a: &mut Side, b: &mut Side) {
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let pump_a = pump_tone(a.session.take_audio_input().expect("in a"), 440.0, stop_rx.clone());
    let pump_b = pump_tone(b.session.take_audio_input().expect("in b"), 660.0, stop_rx);
    let mut out_b = audio_output(b).await;
    let mut out_a = audio_output(a).await;
    let (got_b, got_a) = tokio::join!(collect(&mut out_b, Duration::from_secs(3)), collect(&mut out_a, Duration::from_secs(3)));
    let _ = stop_tx.send(true);
    let _ = tokio::join!(pump_a, pump_b);
    assert_tone(tail_tone(&got_b, 440.0), 440.0, "b");
    assert_tone(tail_tone(&got_a, 660.0), 660.0, "a");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_apps_of_today_agree_on_x25519_mlkem768_over_dtls_13() {
    let _g = serial().lock().await;
    let engine = engine_with(true);
    let (mut a, mut b, da, _) = connect(&engine, &engine).await;
    assert_eq!(da.version, DTLS_13);
    assert_eq!(da.group, X25519_MLKEM768);
    assert!(da.is_post_quantum());
    assert_eq!(a.session.is_post_quantum().await.expect("stats"), Some(true));
    assert_eq!(b.session.is_post_quantum().await.expect("stats"), Some(true));
    sound_crosses(&mut a, &mut b).await;
    // An ICE restart gives the transport new ufrags, not a new handshake:
    // what was agreed is still known under them.
    negotiate(&a, &b, true).await;
    let deadline = tokio::time::Instant::now() + WAIT;
    for side in [&a, &b] {
        loop {
            let d = side.session.dtls().await.expect("stats");
            if d.map(|d| d.group) == Some(X25519_MLKEM768) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "not known after the ICE restart: {d:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// The new app calls an app without the hybrid: the call comes up on
/// X25519, in the same round trip.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_without_the_hybrid_answers_on_x25519() {
    let _g = serial().lock().await;
    let on = engine_with(true);
    let off = engine_with(false);
    let (mut a, mut b, da, _) = connect(&on, &off).await;
    assert_eq!(da.version, DTLS_13);
    assert_eq!(da.group, X25519);
    assert!(!da.is_post_quantum());
    assert_eq!(a.session.is_post_quantum().await.expect("stats"), Some(false));
    sound_crosses(&mut a, &mut b).await;
}

/// A peer without the hybrid calls the new app: the same, the DTLS roles
/// the other way round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_without_the_hybrid_offers_and_x25519_is_agreed() {
    let _g = serial().lock().await;
    let off = engine_with(false);
    let on = engine_with(true);
    let (mut a, mut b, da, _) = connect(&off, &on).await;
    assert_eq!(da.version, DTLS_13);
    assert_eq!(da.group, X25519);
    assert_eq!(b.session.is_post_quantum().await.expect("stats"), Some(false));
    sound_crosses(&mut a, &mut b).await;
}

/// The trait of the core says it of a call between two: unknown before the
/// handshake, the hybrid once connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_core_reads_it_through_its_trait() {
    let _g = serial().lock().await;
    std::env::remove_var("VEYDAN_WEBRTC_DTLS_PQC");
    let engine = RtcEngine::new(AudioMode::Pushed(AudioProcessing::NONE)).expect("engine");
    let a = engine.create_session(vec![], RelayPolicy::Auto, Media::Audio).await.expect("a");
    let b = engine.create_session(vec![], RelayPolicy::Auto, Media::Audio).await.expect("b");
    let (mut ea, mut eb) = (a.events(), b.events());
    assert_eq!(a.post_quantum().await, None, "no handshake yet");
    let offer = a.create_offer().await.expect("offer");
    b.set_remote(&offer, SdpKind::Offer).await.expect("offer at b");
    let answer = b.create_answer().await.expect("answer");
    a.set_remote(&answer, SdpKind::Answer).await.expect("answer at a");
    // The candidates cross as the core would carry them, until both ends
    // are connected.
    let (mut up_a, mut up_b) = (false, false);
    let deadline = tokio::time::Instant::now() + WAIT;
    while !(up_a && up_b) {
        tokio::select! {
            Some(ev) = ea.recv() => match ev {
                CoreEvent::LocalCandidate(c) => b.add_ice(&c).await.expect("a's candidate at b"),
                CoreEvent::ConnectionState(ConnectionState::Connected) => up_a = true,
                _ => {}
            },
            Some(ev) = eb.recv() => match ev {
                CoreEvent::LocalCandidate(c) => a.add_ice(&c).await.expect("b's candidate at a"),
                CoreEvent::ConnectionState(ConnectionState::Connected) => up_b = true,
                _ => {}
            },
            _ = tokio::time::sleep_until(deadline) => panic!("never connected"),
        }
    }
    assert_eq!(a.post_quantum().await, Some(true));
    assert_eq!(b.post_quantum().await, Some(true));
    a.close().await;
    b.close().await;
}
