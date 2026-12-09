// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

use super::*;
use crate::update::Fetcher;
use serde_json::json;
use std::collections::HashMap;
use tauri::test::MockRuntime;
use veydan_core::{db, Directory};

/// A manifest signed by `messenger_transport::Manifest::sign` (the nostr
/// crate), with the key below: what the messenger and `manifest-sign` make.
const BY_NOSTR: &str = include_str!("signed-by-nostr.json");
const BY_NOSTR_KEY: &str = "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917";

/// The secret key of the tests' own events.
const SECRET: [u8; 32] = [7; 32];

fn pubkey() -> String {
    let secp = secp256k1::Secp256k1::signing_only();
    let pair = secp256k1::Keypair::from_seckey_slice(&secp, &SECRET).unwrap();
    hex(&pair.x_only_public_key().0.serialize())
}

/// A signed manifest event as NIP-01 makes it, of `content`.
fn sign_as(kind: u64, d: &str, content: &str) -> String {
    let secp = secp256k1::Secp256k1::signing_only();
    let pair = secp256k1::Keypair::from_seckey_slice(&secp, &SECRET).unwrap();
    let pubkey = hex(&pair.x_only_public_key().0.serialize());
    let tags = vec![vec!["d".to_string(), d.to_string()]];
    let serialized =
        serde_json::to_string(&json!([0, pubkey, 1_765_065_600u64, kind, tags, content])).unwrap();
    let id: [u8; 32] = Sha256::digest(serialized.as_bytes()).into();
    let sig = secp.sign_schnorr_no_aux_rand(&id, &pair);
    json!({
        "id": hex(&id), "pubkey": pubkey, "created_at": 1_765_065_600u64, "kind": kind,
        "tags": tags, "content": content, "sig": hex(&sig.to_byte_array()),
    })
    .to_string()
}

fn document(serial: u64, updates: Value) -> String {
    json!({ "format": FORMAT, "v": 1, "serial": serial, "issued_at": 1, "relays": [], "updates": updates }).to_string()
}

fn signed(serial: u64, updates: Value) -> String {
    sign_as(MANIFEST_KIND, MANIFEST_D, &document(serial, updates))
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn rules(updates: Value) -> Vec<Rule> {
    read_rules(&json!({ "updates": updates })).0
}

// ── The entries ─────────────────────────────────────────────────────────────

#[test]
fn the_entries_that_read_are_taken_and_a_manifest_without_any_has_none() {
    let (read, skipped) = read_rules(&json!({ "updates": [
        { "product": "space", "below": "5.3.0", "level": "block" },
        { "product": "space", "platform": "ios", "below": "5.3.0-rc.2", "level": "warn", "url": "https://apps.apple.com/app/id1" },
        { "product": "notes", "below": "5.0.15", "level": "warn", "note": "a field of a newer manifest" }
    ]}));
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(
        read,
        [
            Rule {
                product: "space".into(),
                platform: None,
                below: v("5.3.0"),
                level: Level::Block,
                url: None
            },
            Rule {
                product: "space".into(),
                platform: Some(Platform::Ios),
                below: v("5.3.0-rc.2"),
                level: Level::Warn,
                url: Some("https://apps.apple.com/app/id1".into()),
            },
            Rule {
                product: "notes".into(),
                platform: None,
                below: v("5.0.15"),
                level: Level::Warn,
                url: None
            },
        ]
    );
    assert_eq!(read_rules(&json!({ "serial": 3 })), (vec![], vec![]));
    assert_eq!(read_rules(&json!({ "updates": null })), (vec![], vec![]));
}

/// A mistake skips its entry, said on the terminal; the others stand.
#[test]
fn an_entry_that_does_not_read_is_skipped_and_the_others_stand() {
    let (read, skipped) = read_rules(&json!({ "updates": [
        "space below 5.3.0",
        { "below": "5.3.0", "level": "block" },
        { "product": "space", "below": "soon", "level": "block" },
        { "product": "space", "below": "5.3.0", "level": "nag" },
        { "product": "space", "platform": "web", "below": "5.3.0", "level": "block" },
        { "product": "space", "platform": 3, "below": "5.3.0", "level": "block" },
        { "product": "chat", "below": "5.3.0", "level": "block", "url": "http://plain.example" },
        { "product": "chat", "below": "9.0.0", "level": "block" },
        { "product": "pass", "below": "5.0.12", "level": "warn" }
    ]}));
    assert_eq!(
        read.iter()
            .map(|r| (r.product.as_str(), r.url.as_deref()))
            .collect::<Vec<_>>(),
        [("chat", None), ("pass", None)]
    );
    assert_eq!(read[0].below, v("5.3.0"), "the first of two entries counts");
    assert_eq!(skipped.len(), 8, "{skipped:?}");
    assert!(skipped[0].starts_with("updates[0]: not an object"));
    assert!(skipped[4].contains("platform \"web\""));
    assert!(
        skipped[6].starts_with("updates[6]: url"),
        "the url is dropped, the entry kept"
    );
    assert!(skipped[7].contains("second entry of chat"));

    assert_eq!(
        read_rules(&json!({ "updates": { "space": "5.3.0" } })).1,
        ["updates is not a list"]
    );
}

#[test]
fn versions_compare_by_the_precedence_of_semver() {
    assert!(is_below(&v("5.2.9"), &v("5.3.0")));
    assert!(
        is_below(&v("5.3.0-rc.2"), &v("5.3.0")),
        "a pre-release is below its release"
    );
    assert!(is_below(&v("5.3.0-rc.2"), &v("5.3.0-rc.10")));
    assert!(is_below(&v("5.3.0-alpha"), &v("5.3.0-rc.1")));
    assert!(!is_below(&v("5.3.0"), &v("5.3.0")));
    assert!(
        !is_below(&v("5.3.0+build.1"), &v("5.3.0+build.2")),
        "build metadata counts for nothing"
    );
    assert!(!is_below(&v("5.3.0"), &v("5.3.0-rc.2")));
    assert!(!is_below(&v("5.10.0"), &v("5.9.0")));
}

/// The entry of the platform before the one of the product; another
/// product's, another platform's and a version not below ask nothing.
#[test]
fn the_entry_of_the_platform_stands_before_the_one_of_the_product() {
    let all = rules(json!([
        { "product": "space", "below": "5.3.0", "level": "block" },
        { "product": "space", "platform": "ios", "below": "5.2.0", "level": "warn" },
        { "product": "chat", "platform": "android", "below": "5.3.0", "level": "warn" },
        { "product": "drive", "below": "9.0.0", "level": "block" }
    ]));
    let level = |product: &str, platform: Platform, current: &str| {
        decide(&all, product, platform, &v(current)).map(|r| r.level)
    };
    assert_eq!(
        level("space", Platform::Desktop, "5.2.5"),
        Some(Level::Block)
    );
    assert_eq!(
        level("space", Platform::Android, "5.3.0-rc.2"),
        Some(Level::Block)
    );
    assert_eq!(level("space", Platform::Android, "5.3.0"), None);
    assert_eq!(
        level("space", Platform::Ios, "5.2.5"),
        None,
        "the platform's entry: below 5.2.0 only"
    );
    assert_eq!(level("space", Platform::Ios, "5.1.9"), Some(Level::Warn));
    assert_eq!(level("chat", Platform::Android, "5.2.5"), Some(Level::Warn));
    assert_eq!(
        level("chat", Platform::Desktop, "5.2.5"),
        None,
        "no entry of chat on a computer"
    );
    assert_eq!(level("notes", Platform::Desktop, "0.0.1"), None);
    assert_eq!(level("pass", Platform::Desktop, "0.0.1"), None);
}

// ── The signature ───────────────────────────────────────────────────────────

/// An event the nostr crate signed (the messenger, `manifest-sign`) holds
/// here too, its content escaped as NIP-01 escapes it.
#[test]
fn a_manifest_signed_by_the_messengers_tooling_holds() {
    let content = verify_signed(BY_NOSTR, BY_NOSTR_KEY).unwrap();
    let read = read_document(&content).unwrap();
    assert_eq!(read.serial, 7);
    assert_eq!(read.rules.len(), 3);
    assert_eq!(read.sources, ["https://cfg.example/manifest.json"]);
    assert_eq!(
        verify_signed(BY_NOSTR, PROJECT_MANIFEST_PUBKEY).unwrap_err(),
        "manifest signed by an unexpected key"
    );
}

#[test]
fn only_the_pinned_keys_signature_of_a_manifest_event_holds() {
    let good = signed(9, json!([]));
    assert!(verify_signed(&good, &pubkey()).is_ok());
    assert!(
        verify_signed(&good, PROJECT_MANIFEST_PUBKEY).is_err(),
        "another key"
    );
    let changed = good.replace("\\\"serial\\\":9", "\\\"serial\\\":99");
    assert_ne!(changed, good);
    assert_eq!(
        verify_signed(&changed, &pubkey()).unwrap_err(),
        "manifest event id does not match"
    );
    // The id made again for the changed content: the signature no longer holds.
    let event: Value = serde_json::from_str(&changed).unwrap();
    let serialized = serde_json::to_string(&json!([
        0,
        event["pubkey"],
        event["created_at"],
        event["kind"],
        event["tags"],
        event["content"]
    ]))
    .unwrap();
    let id = hex(&Sha256::digest(serialized.as_bytes()));
    let forged = changed.replace(event["id"].as_str().unwrap(), &id);
    assert_eq!(
        verify_signed(&forged, &pubkey()).unwrap_err(),
        "manifest signature is invalid"
    );
    assert!(
        verify_signed(&sign_as(1, MANIFEST_D, &document(9, json!([]))), &pubkey()).is_err(),
        "kind"
    );
    assert!(
        verify_signed(
            &sign_as(MANIFEST_KIND, "other", &document(9, json!([]))),
            &pubkey()
        )
        .is_err(),
        "d tag"
    );
    assert!(verify_signed("{}", &pubkey()).is_err());
    let not_a_manifest = sign_as(
        MANIFEST_KIND,
        MANIFEST_D,
        &json!({ "format": "x", "v": 1, "serial": 1 }).to_string(),
    );
    assert!(read_document(&verify_signed(&not_a_manifest, &pubkey()).unwrap()).is_err());
}

// ── What the shell knows ────────────────────────────────────────────────────

fn on(
    product: &'static str,
    platform: Platform,
    current: &str,
    store: Option<&'static str>,
) -> Required {
    Required::on(product, platform, current.into(), store)
}

#[test]
fn block_warn_and_nothing_per_product_and_platform() {
    let updates = json!([
        { "product": "space", "below": "5.3.0", "level": "block" },
        { "product": "chat", "below": "5.3.0", "level": "warn" },
        { "product": "notes", "platform": "android", "below": "5.0.15", "level": "block" }
    ]);
    let answer = |product, platform, current| {
        let required = on(product, platform, current, None);
        required
            .take_signed(&signed(20, updates.clone()), &pubkey())
            .unwrap();
        required.answer()
    };
    let space = answer("space", Platform::Desktop, "5.2.5");
    assert_eq!(
        space,
        UpdateRequired {
            level: Level::Block,
            current: "5.2.5".into(),
            below: Some("5.3.0".into()),
            can_open: true,
            serial: Some(20),
            held: false,
            held_since: None,
        }
    );
    assert_eq!(
        answer("chat", Platform::Android, "5.2.5").level,
        Level::Warn
    );
    assert_eq!(
        answer("chat", Platform::Android, "5.3.0").level,
        Level::None
    );
    assert_eq!(
        answer("notes", Platform::Android, "5.0.14").level,
        Level::Block
    );
    assert_eq!(
        answer("notes", Platform::Desktop, "5.0.14").level,
        Level::None
    );
    let pass = answer("pass", Platform::Ios, "5.0.11");
    assert_eq!(
        pass,
        UpdateRequired {
            level: Level::None,
            current: "5.0.11".into(),
            below: None,
            can_open: false,
            serial: None,
            held: false,
            held_since: None,
        }
    );
    // An iPhone has no place to open without the entry's url.
    assert!(!answer("space", Platform::Ios, "5.2.5").can_open);
    // Nothing known: nothing asked.
    assert_eq!(
        on("space", Platform::Desktop, "5.2.5", None).answer().level,
        Level::None
    );
}

/// A kept event is replaced only by a newer one; the built-in manifest of a
/// module counts when its serial is the higher.
#[test]
fn the_newer_manifest_counts_and_a_kept_one_never_goes_back() {
    let required = on("space", Platform::Desktop, "5.2.5", None);
    assert_eq!(
        required.take_signed(
            &signed(
                20,
                json!([{ "product": "space", "below": "5.3.0", "level": "block" }])
            ),
            &pubkey()
        ),
        Ok(true)
    );
    assert_eq!(
        required.take_signed(&signed(20, json!([])), &pubkey()),
        Ok(false),
        "the same serial"
    );
    assert_eq!(
        required.take_signed(&signed(19, json!([])), &pubkey()),
        Ok(false),
        "an older one"
    );
    assert!(required
        .take_signed(
            &signed(30, json!([])).replace("\"sig\":\"", "\"sig\":\"00"),
            &pubkey()
        )
        .is_err());
    assert_eq!(required.answer().level, Level::Block);

    required.take_built_in(&document(15, json!([]))).unwrap();
    assert_eq!(
        required.answer().level,
        Level::Block,
        "the built-in one is older"
    );
    required
        .take_built_in(&document(
            21,
            json!([{ "product": "space", "below": "5.2.0", "level": "warn" }]),
        ))
        .unwrap();
    assert_eq!(
        required.answer().level,
        Level::None,
        "the built-in one is newer and asks nothing of 5.2.5"
    );

    assert_eq!(
        required.take_signed(
            &signed(
                22,
                json!([{ "product": "space", "below": "5.3.0", "level": "warn" }])
            ),
            &pubkey()
        ),
        Ok(true)
    );
    assert_eq!(required.answer().level, Level::Warn);
    assert_eq!(
        required.urls()[..3],
        MANIFEST_URLS
            .iter()
            .map(|u| u.to_string())
            .collect::<Vec<_>>()[..]
    );
}

#[test]
fn the_page_is_told_only_of_a_change() {
    let required = on("space", Platform::Desktop, "5.2.5", None);
    assert_eq!(
        required.changed().map(|a| a.level),
        Some(Level::None),
        "the first answer"
    );
    assert_eq!(required.changed(), None);
    required
        .take_signed(
            &signed(
                2,
                json!([{ "product": "space", "below": "5.3.0", "level": "warn" }]),
            ),
            &pubkey(),
        )
        .unwrap();
    assert_eq!(required.changed().map(|a| a.level), Some(Level::Warn));
    assert_eq!(required.changed(), None);
}

#[test]
fn the_button_opens_the_entrys_url_the_store_or_the_release_page() {
    const ENDPOINT: &str =
        "https://github.com/veydanproject/Veydan-Space/releases/latest/download/latest.json";
    let url = Some("https://apps.apple.com/app/id1".to_string());
    assert_eq!(
        place(
            url.clone(),
            Some("appstore"),
            Platform::Ios,
            "net.veydan.mobile",
            Some(ENDPOINT)
        ),
        url
    );
    assert_eq!(
        place(
            None,
            Some("appstore"),
            Platform::Ios,
            "net.veydan.mobile",
            Some(ENDPOINT)
        ),
        None
    );
    assert_eq!(
        place(
            None,
            Some("play"),
            Platform::Android,
            "net.veydan.mobile",
            Some(ENDPOINT)
        )
        .as_deref(),
        Some("https://play.google.com/store/apps/details?id=net.veydan.mobile")
    );
    assert_eq!(
        place(
            Some("https://veydan.net/space".into()),
            Some("play"),
            Platform::Android,
            "net.veydan.mobile",
            Some(ENDPOINT)
        )
        .as_deref(),
        Some("https://play.google.com/store/apps/details?id=net.veydan.mobile"),
        "a copy of Play opens Play, whatever the entry says"
    );
    assert_eq!(
        place(
            url.clone(),
            None,
            Platform::Desktop,
            "net.veydan.space",
            Some(ENDPOINT)
        ),
        url,
        "the entry's address before the release page"
    );
    let release = Some("https://github.com/veydanproject/Veydan-Space/releases/latest".to_string());
    assert_eq!(
        place(
            None,
            None,
            Platform::Android,
            "net.veydan.mobile",
            Some(ENDPOINT)
        ),
        release
    );
    assert_eq!(
        place(
            None,
            None,
            Platform::Desktop,
            "net.veydan.space",
            Some(ENDPOINT)
        ),
        release
    );
    assert_eq!(
        place(None, None, Platform::Desktop, "net.veydan.space", None),
        None
    );
}

// ── Kept between starts, and asked for ─────────────────────────────────────

async fn app() -> (tauri::App<MockRuntime>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA])
        .await
        .unwrap();
    let app = tauri::test::mock_app();
    app.manage(Core::new(pool, dir.path().to_owned(), Directory::default()));
    (app, dir)
}

fn db(app: &tauri::App<MockRuntime>) -> sqlx::Pool<sqlx::Sqlite> {
    app.state::<Core>().db.clone()
}

/// The trap of a field new to a build: what is kept is the event as it
/// came, never a document written again by a build, so the next start
/// (another build, its own rules) reads every entry, here one with a field
/// this build does not know. A kept event that does not hold counts for
/// nothing.
#[test]
fn the_event_given_is_kept_as_it_came_and_read_again_at_the_next_start() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        app.manage(on("space", Platform::Android, "5.2.5", None));
        let event = signed(
            31,
            json!([{ "product": "space", "below": "5.3.0", "level": "block", "since": "a field of a later format" }]),
        );
        offer_signed_by(app.handle(), &event, &pubkey()).await;
        assert_eq!(
            settings::get(&db(&app), KEY).await.as_deref(),
            Some(event.as_str()),
            "as it came"
        );
        assert_eq!(app.state::<Required>().answer().level, Level::Block);

        // The next start.
        let next = on("space", Platform::Android, "5.2.5", None);
        load(&next, &db(&app), &pubkey()).await;
        assert_eq!(next.answer().level, Level::Block);
        assert_eq!(next.answer().serial, Some(31));

        // An edit of the setting is not the project's signature.
        settings::set(&db(&app), KEY, &event.replace("5.3.0", "9.9.9"))
            .await
            .unwrap();
        let edited = on("space", Platform::Android, "5.2.5", None);
        load(&edited, &db(&app), &pubkey()).await;
        assert_eq!(edited.answer().level, Level::None);

        // An older event given later is not kept.
        settings::set(&db(&app), KEY, &event).await.unwrap();
        offer_signed_by(app.handle(), &signed(30, json!([])), &pubkey()).await;
        assert_eq!(
            settings::get(&db(&app), KEY).await.as_deref(),
            Some(event.as_str())
        );
    });
}

/// Answers each place with what the test laid there, and counts the asks.
#[derive(Default)]
struct Places {
    bodies: HashMap<String, Result<String, String>>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl Fetcher for Places {
    async fn get(&self, url: &str) -> Result<String, String> {
        self.asked.lock().unwrap().push(url.to_string());
        self.bodies
            .get(url)
            .cloned()
            .unwrap_or_else(|| Err("HTTP 404".into()))
    }
}

/// Every place is asked and the newest manifest signed by the project
/// wins: a mirror behind, asked first, does not.
#[test]
fn the_newest_manifest_signed_by_the_project_wins_wherever_it_is() {
    let urls: Vec<String> = [
        "https://a.example/m.json",
        "https://b.example/m.json",
        "https://c.example/m.json",
        "https://d.example/m.json",
        "https://e.example/m.json",
    ]
    .iter()
    .map(|u| u.to_string())
    .collect();
    let behind = signed(
        5,
        json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
    );
    let newest = signed(8, json!([]));
    let mut places = Places::default();
    places.bodies.insert(urls[0].clone(), Ok(behind.clone()));
    places.bodies.insert(
        urls[1].clone(),
        Ok(sign_as(MANIFEST_KIND, MANIFEST_D, &document(60, json!([])))
            .replace("\"sig\":\"", "\"sig\":\"ff")),
    );
    places.bodies.insert(
        urls[2].clone(),
        Ok(format!(
            "{}{}",
            signed(70, json!([])),
            " ".repeat(MAX_MANIFEST_BYTES)
        )),
    );
    places.bodies.insert(urls[3].clone(), Ok(newest.clone()));
    let got = tauri::async_runtime::block_on(fetch_signed(&places, &urls, &pubkey()));
    assert_eq!(got, Ok(newest));
    assert_eq!(
        places.asked.lock().unwrap().len(),
        5,
        "every place is asked"
    );

    let none =
        tauri::async_runtime::block_on(fetch_signed(&Places::default(), &urls[..2], &pubkey()))
            .unwrap_err();
    assert!(
        none.contains("https://a.example/m.json: HTTP 404")
            && none.contains("https://b.example/m.json"),
        "{none}"
    );
}

#[test]
fn the_shell_asks_once_a_day_and_every_few_minutes_while_an_update_is_asked_for() {
    let day = Some(INTERVAL_SECS);
    assert!(due(None, None, 1000, day));
    assert!(!due(Some(1000), None, 1000 + INTERVAL_SECS - 1, day));
    assert!(due(Some(1000), None, 1000 + INTERVAL_SECS, day));
    assert!(due(Some(5000), None, 1000, day), "the clock went back");
    assert!(!due(None, None, 1000, None), "nobody asks for it");
    // While an update is asked for.
    let retry = Some(RETRY_SECS);
    assert!(!due(Some(1000), None, 1000 + RETRY_SECS - 1, retry));
    assert!(due(Some(1000), None, 1000 + RETRY_SECS, retry));
    // A failed ask is no check, but the next waits a little.
    assert!(!due(
        Some(1000),
        Some(1000 + INTERVAL_SECS),
        1000 + INTERVAL_SECS + RETRY_SECS - 1,
        day
    ));
    assert!(due(
        Some(1000),
        Some(1000 + INTERVAL_SECS),
        1000 + INTERVAL_SECS + RETRY_SECS,
        day
    ));
}

/// A product without the messenger: the shell asks the project's hosts
/// (GitHub only when they fail), takes the signed manifest, keeps it; under
/// a warning it asks again every hour, and a failed ask is not a check.
#[test]
fn a_product_without_a_module_that_asks_for_the_manifest_asks_for_it_itself() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        app.manage(on("notes", Platform::Desktop, "5.0.14", None));
        let event = signed(
            40,
            json!([{ "product": "notes", "below": "5.0.15", "level": "warn" }]),
        );
        let mut places = Places::default();
        places
            .bodies
            .insert(MANIFEST_URLS[1].to_string(), Ok(event.clone()));

        const T: u64 = 1_000_000;
        ask_when_due_on(app.handle(), &places, T, &pubkey()).await;
        assert_eq!(
            places.asked.lock().unwrap().as_slice(),
            &MANIFEST_URLS[..2],
            "GitHub is not asked when a host of the project answers"
        );
        assert_eq!(app.state::<Required>().answer().level, Level::Warn);
        assert_eq!(
            settings::get(&db(&app), KEY).await.as_deref(),
            Some(event.as_str())
        );
        assert_eq!(
            settings::get(&db(&app), KEY_CHECKED).await.as_deref(),
            Some("1000000")
        );

        // A warning: asked again an hour later, not every few minutes.
        ask_when_due_on(app.handle(), &places, T + RETRY_SECS, &pubkey()).await;
        ask_when_due_on(app.handle(), &places, T + HOUR_SECS - 1, &pubkey()).await;
        assert_eq!(places.asked.lock().unwrap().len(), 2);
        // Every place fails now: GitHub is asked last, no check is written.
        let failing = Places::default();
        ask_when_due_on(app.handle(), &failing, T + HOUR_SECS, &pubkey()).await;
        assert_eq!(failing.asked.lock().unwrap().as_slice(), MANIFEST_URLS);
        assert_eq!(
            settings::get(&db(&app), KEY_CHECKED).await.as_deref(),
            Some("1000000"),
            "a failed ask is not a check"
        );
        ask_when_due_on(app.handle(), &failing, T + HOUR_SECS + 1, &pubkey()).await;
        assert_eq!(failing.asked.lock().unwrap().len(), 3, "not again at once");
        ask_when_due_on(
            app.handle(),
            &failing,
            T + HOUR_SECS + RETRY_SECS,
            &pubkey(),
        )
        .await;
        assert_eq!(
            failing.asked.lock().unwrap().len(),
            6,
            "a failed ask is tried again"
        );

        // The manifest lifts it: the next ask takes the newer one, and then
        // the shell asks once a day again.
        let lifted = signed(41, json!([]));
        let mut places = Places::default();
        places
            .bodies
            .insert(MANIFEST_URLS[0].to_string(), Ok(lifted.clone()));
        ask_when_due_on(app.handle(), &places, T + 2 * HOUR_SECS, &pubkey()).await;
        assert_eq!(app.state::<Required>().answer().level, Level::None);
        ask_when_due_on(app.handle(), &places, T + 3 * HOUR_SECS, &pubkey()).await;
        assert_eq!(places.asked.lock().unwrap().len(), 2, "a day now");
        ask_when_due_on(
            app.handle(),
            &places,
            T + 2 * HOUR_SECS + INTERVAL_SECS,
            &pubkey(),
        )
        .await;
        assert_eq!(places.asked.lock().unwrap().len(), 4);
    });
}

/// [`ask_when_due`].
async fn ask_when_due_on(
    app: &tauri::AppHandle<MockRuntime>,
    places: &Places,
    now: u64,
    pinned: &str,
) {
    ask_when_due(app, places, now, pinned).await;
}

/// The messenger with the Veydan servers asks for the manifest itself: the
/// shell asks nobody while nothing is asked of the build; with its own
/// servers chosen (or no module saying anything) the shell asks; while an
/// update is asked for, it asks every few minutes whoever else does.
#[test]
fn the_shell_asks_whenever_no_module_asks_and_always_while_an_update_is_asked_for() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        app.manage(on("chat", Platform::Desktop, "5.2.5", None));
        let required = app.state::<Required>();
        assert_eq!(
            required.interval(),
            Some(INTERVAL_SECS),
            "no module said anything"
        );
        module_asks(app.handle(), true);
        assert_eq!(required.interval(), None);
        let places = Places::default();
        ask_when_due_on(app.handle(), &places, 1_000_000, &pubkey()).await;
        assert!(places.asked.lock().unwrap().is_empty());

        offer_built_in(
            app.handle(),
            &document(
                3,
                json!([{ "product": "chat", "below": "5.3.0", "level": "block" }]),
            ),
        )
        .await;
        assert_eq!(required.answer().level, Level::Block);
        assert_eq!(
            settings::get(&db(&app), KEY).await,
            None,
            "a built-in manifest is not kept"
        );
        assert_eq!(
            required.interval(),
            Some(RETRY_SECS),
            "a block: asked again soon"
        );
        module_asks(app.handle(), false);
        assert_eq!(required.interval(), Some(RETRY_SECS));
    });
}

/// A block is obeyed at once until the page shows the app; one learned
/// after it is held, with the time the hold began; a warning that turns into
/// a block before the page shows the app is obeyed at once; a debug build
/// holds every block of a manifest.
#[test]
fn a_block_learned_after_the_app_is_shown_is_held() {
    tauri::async_runtime::block_on(async {
        let block = json!([{ "product": "space", "below": "5.3.0", "level": "block" }]);
        let (app, _dir) = app().await;
        app.manage(on("space", Platform::Desktop, "5.2.5", None));
        let required = app.state::<Required>();
        // A warning at the start, a block before the page shows the app.
        required
            .take_signed(
                &signed(
                    19,
                    json!([{ "product": "space", "below": "5.3.0", "level": "warn" }]),
                ),
                &pubkey(),
            )
            .unwrap();
        assert_eq!(required.changed().map(|a| a.level), Some(Level::Warn));
        required
            .take_signed(&signed(20, block.clone()), &pubkey())
            .unwrap();
        let answer = required.changed().unwrap();
        assert_eq!(
            (answer.level, answer.held, answer.held_since),
            (Level::Block, false, None)
        );
        assert!(required.enforced());

        // A page that says it shows the app under it changes nothing.
        shown(app.handle(), "app").unwrap();
        assert!(required.enforced());
        // Lifted, the page shows the app, then asked again — held.
        required
            .take_signed(&signed(21, json!([])), &pubkey())
            .unwrap();
        assert_eq!(required.changed().map(|a| a.level), Some(Level::None));
        shown(app.handle(), "app").unwrap();
        required
            .take_signed(&signed(22, block.clone()), &pubkey())
            .unwrap();
        let answer = required.changed().unwrap();
        assert!(answer.held && answer.held_since.is_some());
        assert!(!required.enforced());
        // The page obeys it (a safe moment): the screen is on.
        shown(app.handle(), "update").unwrap();
        assert!(required.enforced());
        assert!(shown(app.handle(), "other").is_err());

        // A build that does not enforce a block of a manifest (debug).
        let mut dev = on("space", Platform::Desktop, "5.2.5", None);
        dev.enforce = false;
        dev.take_signed(&signed(20, block), &pubkey()).unwrap();
        assert!(dev.changed().unwrap().held);
        assert_eq!(
            Required::new("space", "5.2.5".into(), None).enforce,
            !cfg!(debug_assertions),
            "no way around a block in a release build"
        );
    });
}

/// The modules that talk to the network and sync stand still under a block
/// in place of the app, through the start the app runs (`app::Start::run`
/// asks [`at_start`]; `Shell::start_modules` and a switch ask
/// [`stands_still`]): a block kept at the last start keeps them from
/// starting; lifted, they start; a block learned once the app is on the
/// screen stops nothing until the page obeys it.
#[test]
fn the_modules_that_talk_to_the_network_stand_still_under_a_block() {
    tauri::async_runtime::block_on(async {
        let block = json!([{ "product": "space", "below": "5.3.0", "level": "block" }]);
        let (app, _dir) = app().await;
        app.manage(veydan_sync_host::SyncManager::new(
            veydan_sync_host::Registry::new(),
        ));
        settings::set(&db(&app), KEY, &signed(30, block.clone()))
            .await
            .unwrap();
        let required = on("space", Platform::Desktop, "5.2.5", None);
        load(&required, &db(&app), &pubkey()).await;
        app.manage(required);
        let sync = || app.state::<veydan_sync_host::SyncManager>().stands_still();

        assert!(!at_start(app.handle()), "the modules do not start");
        assert!(stands_still(app.handle()) && sync());
        let acts = std::sync::Arc::new(AtomicU64::new(0));
        let seen = acts.clone();
        on_still(
            app.handle(),
            Box::new(move || {
                seen.fetch_add(1, Ordering::SeqCst);
            }),
        );

        // Lifted: they start again.
        let mut places = Places::default();
        places
            .bodies
            .insert(MANIFEST_URLS[0].to_string(), Ok(signed(31, json!([]))));
        ask(app.handle(), &places, 1_000_000, &pubkey())
            .await
            .unwrap();
        assert!(!stands_still(app.handle()) && !sync());
        assert_eq!(acts.load(Ordering::SeqCst), 1);

        // Learned once the app is shown: held, nothing stops yet.
        shown(app.handle(), "app").unwrap();
        let mut places = Places::default();
        places
            .bodies
            .insert(MANIFEST_URLS[0].to_string(), Ok(signed(32, block)));
        ask(app.handle(), &places, 1_000_400, &pubkey())
            .await
            .unwrap();
        assert!(app.state::<Required>().answer().held);
        assert!(!stands_still(app.handle()) && !sync());
        assert_eq!(acts.load(Ordering::SeqCst), 1);
        // The page obeys it at a safe moment: they stop, once.
        shown(app.handle(), "update").unwrap();
        assert!(stands_still(app.handle()) && sync());
        assert_eq!(acts.load(Ordering::SeqCst), 2);
        shown(app.handle(), "update").unwrap();
        assert_eq!(acts.load(Ordering::SeqCst), 2);
        // Applied in the shell: a page opened later (another window, a
        // reload) that says it shows the app changes nothing, and is told
        // the block, not a held one.
        shown(app.handle(), "app").unwrap();
        assert!(stands_still(app.handle()) && sync());
        assert_eq!(acts.load(Ordering::SeqCst), 2);
        let answer = app.state::<Required>().answer();
        assert_eq!((answer.level, answer.held), (Level::Block, false));
        // Lifted: they go again, and the next block is held anew.
        let mut places = Places::default();
        places
            .bodies
            .insert(MANIFEST_URLS[0].to_string(), Ok(signed(33, json!([]))));
        ask(app.handle(), &places, 1_000_800, &pubkey())
            .await
            .unwrap();
        assert!(!stands_still(app.handle()) && !sync());
        assert_eq!(acts.load(Ordering::SeqCst), 3);
        app.state::<Required>()
            .take_signed(
                &signed(
                    34,
                    json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
                ),
                &pubkey(),
            )
            .unwrap();
        assert!(app.state::<Required>().answer().held);

        // A start without a block starts them; so does a debug preview,
        // which only shows the screen.
        let (other, _other_dir) = self::app().await;
        let mut dev = on("space", Platform::Desktop, "5.2.5", None);
        dev.preview = preview("block");
        other.manage(dev);
        assert!(at_start(other.handle()) && !stands_still(other.handle()));
    });
}

/// A held block takes the screen at a safe moment, decided by the shell:
/// the app away ten minutes with no call and no editor busy in any window,
/// or a day after the hold began whatever the editors — never in a call.
#[test]
fn a_held_block_takes_the_screen_at_a_safe_moment_of_every_window() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        app.manage(on("space", Platform::Desktop, "5.2.5", None));
        let required = app.state::<Required>();
        shown(app.handle(), "app").unwrap();
        required
            .take_signed(
                &signed(
                    20,
                    json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
                ),
                &pubkey(),
            )
            .unwrap();
        required.note_hold(1_000);
        assert!(required.answer().held);
        let away = 2_000;

        // On the screen, or away less than ten minutes: nothing.
        look(app.handle(), away + SAFE_AWAY_SECS, 0);
        look(app.handle(), away + SAFE_AWAY_SECS - 1, away);
        assert!(!required.enforced());
        // Away ten minutes, an editor busy in a second window, or a call in it: nothing.
        busy(app.handle(), "main", false, false, 1_000);
        busy(app.handle(), "note-1", false, true, 1_000);
        look(app.handle(), away + SAFE_AWAY_SECS, away);
        assert!(!required.enforced());
        busy(app.handle(), "note-1", true, false, 1_000);
        look(app.handle(), away + SAFE_AWAY_SECS, away);
        look(app.handle(), 1_000 + HOLD_MAX_SECS, away);
        assert!(!required.enforced(), "never in a call");
        // The editor busy, a day after the hold began: taken.
        busy(app.handle(), "note-1", false, true, 1_000);
        look(app.handle(), 1_000 + HOLD_MAX_SECS, 0);
        assert!(required.enforced());
        assert!(!required.answer().held);

        // Away ten minutes, nothing busy anywhere: taken.
        let (other, _other_dir) = self::app().await;
        other.manage(on("space", Platform::Desktop, "5.2.5", None));
        let held = other.state::<Required>();
        shown(other.handle(), "app").unwrap();
        held.take_signed(
            &signed(
                20,
                json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
            ),
            &pubkey(),
        )
        .unwrap();
        held.note_hold(1_000);
        busy(other.handle(), "main", false, false, 1_000);
        look(other.handle(), away + SAFE_AWAY_SECS, away);
        assert!(held.enforced());
    });
}

/// A held block with the app away: a browser a module launched, a terminal
/// open, a transfer under way count as an editor busy, said by the module
/// (`busy_while`); the day of the hold still ends them.
#[test]
fn what_a_module_runs_keeps_a_held_block_off_like_an_editor() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        app.manage(on("space", Platform::Desktop, "5.2.5", None));
        let required = app.state::<Required>();
        shown(app.handle(), "app").unwrap();
        required
            .take_signed(
                &signed(
                    20,
                    json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
                ),
                &pubkey(),
            )
            .unwrap();
        required.note_hold(1_000);
        let runs = std::sync::Arc::new(AtomicBool::new(true));
        let probe = runs.clone();
        busy_while(app.handle(), move || probe.load(Ordering::SeqCst));
        busy(app.handle(), "main", false, false, 1_000);
        let away = 2_000;

        look(app.handle(), away + SAFE_AWAY_SECS, away);
        assert!(!required.enforced(), "a browser runs: the person works in it");
        look(app.handle(), 1_000 + HOLD_MAX_SECS, away);
        assert!(required.enforced(), "the day of the hold ends it");

        // The same block, the browser closed: away ten minutes is enough.
        let (other, _other_dir) = self::app().await;
        other.manage(on("space", Platform::Desktop, "5.2.5", None));
        let held = other.state::<Required>();
        shown(other.handle(), "app").unwrap();
        held.take_signed(
            &signed(
                20,
                json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
            ),
            &pubkey(),
        )
        .unwrap();
        held.note_hold(1_000);
        let probe = runs.clone();
        busy_while(other.handle(), move || probe.load(Ordering::SeqCst));
        look(other.handle(), away + SAFE_AWAY_SECS, away);
        assert!(!held.enforced());
        runs.store(false, Ordering::SeqCst);
        look(other.handle(), away + SAFE_AWAY_SECS, away);
        assert!(held.enforced());
    });
}

/// A phone back from the background: what its page said of an editor
/// before it left does not hold the block off — it says anew only now, and
/// the time away is over by then. A call said before stays a call.
#[test]
fn a_phone_back_from_the_background_does_not_trust_an_editor_said_before_it_left() {
    tauri::async_runtime::block_on(async {
        let away = 2_000;
        for (call, taken) in [(false, true), (true, false)] {
            let (app, _dir) = app().await;
            app.manage(on("space", Platform::Android, "5.2.5", None));
            let required = app.state::<Required>();
            shown(app.handle(), "app").unwrap();
            required
                .take_signed(
                    &signed(
                        20,
                        json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
                    ),
                    &pubkey(),
                )
                .unwrap();
            required.note_hold(1_000);
            busy(app.handle(), "main", call, true, away - 5);
            look(app.handle(), away + SAFE_AWAY_SECS, away);
            assert!(!required.enforced(), "a look while away trusts it");
            returned(app.handle(), away + SAFE_AWAY_SECS, away);
            assert_eq!(required.enforced(), taken, "call {call}");
        }
    });
}

/// The preview of a debug build shows each answer without a manifest.
#[test]
fn a_debug_build_previews_the_screen_and_the_banner() {
    for (word, level, held) in [
        ("block", Level::Block, false),
        ("held", Level::Block, true),
        ("warn", Level::Warn, false),
    ] {
        let mut dev = on("space", Platform::Desktop, "5.2.5", None);
        dev.preview = preview(word);
        let answer = dev.answer();
        assert_eq!((answer.level, answer.held), (level, held), "{word}");
        assert_eq!(answer.below.as_deref(), Some("99.0.0"));
        assert_eq!(
            dev.interval(),
            Some(INTERVAL_SECS),
            "a preview asks nothing more"
        );
    }
    assert_eq!(preview("yes"), None);
}

/// Every few minutes only while the screen of a block is on; hourly under a
/// warning or a held block; daily otherwise; each but the retry with the
/// run's jitter; a metered network is no reason to wait (the platform's
/// word is not even asked).
#[test]
fn the_ask_is_often_only_while_the_screen_of_a_block_is_on() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        let mut required = on("space", Platform::Desktop, "5.2.5", None);
        required.jitter = 200;
        app.manage(required);
        let required = app.state::<Required>();
        assert_eq!(required.interval(), Some(INTERVAL_SECS + INTERVAL_SECS / 5));
        required
            .take_signed(
                &signed(
                    20,
                    json!([{ "product": "space", "below": "5.3.0", "level": "warn" }]),
                ),
                &pubkey(),
            )
            .unwrap();
        assert_eq!(
            required.interval(),
            Some(HOUR_SECS + HOUR_SECS / 5),
            "a warning"
        );
        shown(app.handle(), "app").unwrap();
        required
            .take_signed(
                &signed(
                    21,
                    json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
                ),
                &pubkey(),
            )
            .unwrap();
        assert_eq!(
            required.interval(),
            Some(HOUR_SECS + HOUR_SECS / 5),
            "a held block"
        );

        // Asked under a held block when due.
        let places = Places::default();
        ask_when_due(app.handle(), &places, 1_000_000, &pubkey()).await;
        assert_eq!(places.asked.lock().unwrap().len(), 3);
        // The screen of the block is on: every few minutes.
        shown(app.handle(), "update").unwrap();
        assert_eq!(required.interval(), Some(RETRY_SECS));
        ask_when_due(app.handle(), &places, 1_000_000 + RETRY_SECS, &pubkey()).await;
        assert_eq!(places.asked.lock().unwrap().len(), 6);
    });
}

/// The kept block is asked about again at once at the start, not after the
/// twenty seconds of an ordinary start or a day; «Check again» asks at once.
#[test]
fn a_kept_block_is_asked_about_at_once_and_check_again_asks_now() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        let event = signed(
            30,
            json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
        );
        settings::set(&db(&app), KEY, &event).await.unwrap();
        settings::set(&db(&app), KEY_CHECKED, "999999")
            .await
            .unwrap();
        let required = on("space", Platform::Desktop, "5.2.5", None);
        load(&required, &db(&app), &pubkey()).await;
        app.manage(required);

        let mut places = Places::default();
        places
            .bodies
            .insert(MANIFEST_URLS[2].to_string(), Ok(signed(31, json!([]))));
        assert!(first_ask(app.handle(), &places, 1_000_000, &pubkey()).await);
        assert_eq!(
            places.asked.lock().unwrap().len(),
            3,
            "the project's hosts fail, GitHub has it"
        );
        assert_eq!(
            app.state::<Required>().answer().level,
            Level::None,
            "lifted"
        );
        // Nothing asked now: the first ask waits.
        assert!(!first_ask(app.handle(), &places, 1_000_001, &pubkey()).await);

        // «Check again» asks whatever the time, and says when nothing came.
        let answer = check_again(app.handle(), &places, 1_000_002, &pubkey())
            .await
            .unwrap();
        assert_eq!(answer.level, Level::None);
        assert_eq!(places.asked.lock().unwrap().len(), 6);
        let offline = check_again(app.handle(), &Places::default(), 1_000_003, &pubkey())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            offline.contains("update_required_check_failed"),
            "{offline}"
        );
        assert!(offline.contains("HTTP 404"), "{offline}");
    });
}

/// A bridge of the messenger that answers what the test laid there, and
/// keeps what it was asked.
#[derive(Default)]
struct Bridge {
    bodies: HashMap<String, String>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl crate::seams::ManifestBridge for Bridge {
    fn fetch<'a>(
        &'a self,
        urls: &'a [String],
    ) -> crate::seams::SeamFuture<'a, Vec<Result<String, String>>> {
        Box::pin(async move {
            self.asked.lock().unwrap().extend(urls.iter().cloned());
            Ok(urls
                .iter()
                .map(|u| {
                    self.bodies
                        .get(u)
                        .cloned()
                        .ok_or_else(|| "HTTP 404".to_string())
                })
                .collect())
        })
    }
}

/// Under the screen of a block whose places and GitHub are out of reach,
/// the manifest alone comes through a bridge, last, from the project's
/// places only, and is held to the same signature; never while no block
/// stands in place of the app.
#[test]
fn under_a_block_the_manifest_alone_comes_through_a_bridge_last() {
    tauri::async_runtime::block_on(async {
        let (app, _dir) = app().await;
        let event = signed(
            30,
            json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
        );
        settings::set(&db(&app), KEY, &event).await.unwrap();
        let required = on("space", Platform::Desktop, "5.2.5", None);
        load(&required, &db(&app), &pubkey()).await;
        app.manage(required);
        assert!(app.state::<Required>().enforced());

        let mut bridge = Bridge::default();
        // Not the project's signature: not taken, whichever way it came.
        bridge.bodies.insert(
            MANIFEST_URLS[0].to_string(),
            sign_as(MANIFEST_KIND, MANIFEST_D, &document(40, json!([])))
                .replace(&pubkey(), &"0".repeat(64)),
        );
        bridge
            .bodies
            .insert(MANIFEST_URLS[1].to_string(), signed(31, json!([])));
        let bridge = std::sync::Arc::new(bridge);
        let seam: std::sync::Arc<dyn crate::seams::ManifestBridge> = bridge.clone();
        crate::seams::provide(app.handle(), seam);

        let places = Places::default();
        check_again(app.handle(), &places, 1_000_000, &pubkey())
            .await
            .unwrap();
        assert_eq!(
            places.asked.lock().unwrap().len(),
            3,
            "the places and GitHub first"
        );
        assert_eq!(
            *bridge.asked.lock().unwrap(),
            vec![MANIFEST_URLS[0].to_string(), MANIFEST_URLS[1].to_string()],
            "the project's places only"
        );
        assert_eq!(
            app.state::<Required>().answer().level,
            Level::None,
            "lifted"
        );
        assert_eq!(
            settings::get(&db(&app), KEY).await,
            bridge.bodies.get(MANIFEST_URLS[1]).cloned(),
            "kept as it came"
        );

        // No block: nothing goes through a bridge.
        let _ = check_again(app.handle(), &places, 1_000_001, &pubkey()).await;
        assert_eq!(bridge.asked.lock().unwrap().len(), 2);
    });
}

/// A warning no ask can renew (own servers chosen, the shell's own ask off)
/// is not shown; a block stays.
#[test]
fn a_warning_nobody_renews_is_not_shown_a_block_is() {
    let mut required = on("space", Platform::Desktop, "5.2.5", None);
    required.own_fetch = false;
    required
        .take_signed(
            &signed(
                20,
                json!([{ "product": "space", "below": "5.3.0", "level": "warn" }]),
            ),
            &pubkey(),
        )
        .unwrap();
    assert_eq!(required.answer().level, Level::None);
    required.module_asks.store(true, Ordering::SeqCst);
    assert_eq!(required.answer().level, Level::Warn);
    required.module_asks.store(false, Ordering::SeqCst);
    required
        .take_signed(
            &signed(
                21,
                json!([{ "product": "space", "below": "5.3.0", "level": "block" }]),
            ),
            &pubkey(),
        )
        .unwrap();
    assert_eq!(required.answer().level, Level::Block);
}

/// The manifest the project published (copied here from the folder the
/// project keeps it in, which no snapshot holds) holds against the key the shell
/// pins; being older than the one built in, a fresh install does not take it.
#[test]
fn the_projects_real_manifest_holds_and_an_old_one_is_not_taken() {
    const REAL: &str = include_str!("project-6.json");
    let read = read_document(&verify_signed(REAL, PROJECT_MANIFEST_PUBKEY).unwrap()).unwrap();
    assert_eq!(read.serial, 6);
    let mut fresh = on("space", Platform::Desktop, "5.2.5", None);
    fresh.floor = MIN_SERIAL;
    assert!(fresh
        .take_signed(REAL, PROJECT_MANIFEST_PUBKEY)
        .unwrap_err()
        .contains("older than the one built into this build"));
}

#[test]
fn only_an_https_address_of_the_project_or_a_store_is_opened() {
    for good in [
        "https://apps.apple.com/app/veydan/id123",
        "https://play.google.com/store/apps/details?id=net.veydan.mobile",
        "https://github.com/veydanproject/Veydan-Space/releases/latest",
        "https://github.com/veydanproject/Veydan-Space/releases",
        "https://github.com/veydanproject/Veydan-Space/releases/tag/v5.3.0",
        "https://veydan.net/download",
        "https://www.veydan.net/space#top",
        "https://my.veydan.net/",
    ] {
        assert!(allowed_url(good), "{good}");
    }
    for bad in [
        "http://veydan.net/",
        "https://veydan.net.evil.example/",
        "https://evilveydan.net/",
        "https://github.com/someone/Veydan-Space",
        "https://github.com/veydanproject/Veydan-Space",
        "https://github.com/veydanproject/Veydan-Space/blob/main/x",
        "https://github.com/veydanproject//releases",
        "https://github.com/veydanproject/Veydan-Space/releasesx",
        "https://eu-1-media.veydan.net/blob",
        "https://git.veydan.net/veydanproject",
        "https://My.veydan.net/",
        "https://veydan.net\u{ff0e}evil/",
        "https://github.com/veydanproject/../someone/x",
        "https://github.com/veydanproject/%2e%2e/someone/x",
        "https://veydan.net@evil.example/",
        "https://veydan.net:8443/",
        "https://veydan.net/a\nb",
        "https://veydan.net/a\u{7}b",
        "https://veydan.net/a b",
        "https://veydan.net\\@evil.example/",
        "https://",
    ] {
        assert!(!allowed_url(bad), "{bad:?}");
    }
    let (read, skipped) = read_rules(&json!({ "updates": [
        { "product": "space", "below": "5.3.0", "level": "block", "url": "https://evil.example/space" }
    ]}));
    assert_eq!(read[0].url, None);
    assert_eq!(read[0].level, Level::Block, "the entry stands");
    assert!(skipped[0].contains("not an https address of the project"));
}

/// `below` is read exactly as semver reads it: what manifest-sign refuses
/// the apps skip.
#[test]
fn below_is_exactly_a_semver_version() {
    for bad in ["v5.3.0", " 5.3.0", "5.3", "05.3.0", "5.3.0-", "5.3.0-rc..1"] {
        let (read, skipped) = read_rules(&json!({ "updates": [
            { "product": "space", "below": bad, "level": "block" }
        ]}));
        assert!(read.is_empty() && skipped.len() == 1, "{bad:?}");
    }
    assert_eq!(
        rules(json!([{ "product": "space", "below": "5.3.0-rc.2+b.7", "level": "warn" }])).len(),
        1
    );
}

/// The shell takes no manifest older than its floor: never above the one
/// built into the messenger, which the messenger may give it. Read from the
/// file, so it runs wherever the shell is tested; a snapshot without the
/// messenger (Notes, Pass) has no file and nothing to hold.
#[test]
fn the_floor_is_not_above_the_manifest_built_into_the_messenger() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../messenger/transport/manifest/embedded.json"
    );
    let Ok(text) = std::fs::read_to_string(path) else {
        eprintln!("no messenger in this tree: {path}");
        return;
    };
    let built_in: Value = serde_json::from_str(&text).unwrap();
    let serial = built_in["serial"].as_u64().expect("a serial");
    assert!(MIN_SERIAL <= serial, "MIN_SERIAL {MIN_SERIAL} > {serial}");
}
