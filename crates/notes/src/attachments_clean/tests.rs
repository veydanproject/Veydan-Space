// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

use super::*;
use crate::files::documents_dir;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use veydan_core::Core;

fn touch(path: &Path, at: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at)
        .unwrap();
}

/// A note with `old.png` older and `new.png` newer than its file. Returns
/// the row.
fn note(root: &Path, id: &str, body: &[u8]) -> (String, String) {
    let file = root.join(format!("{id}.md"));
    std::fs::write(&file, body).unwrap();
    let at = SystemTime::now() - Duration::from_secs(3600);
    touch(&file, at);
    let dir = attachments_dir_for(&file, id);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, mtime) in [
        ("old.png", at - Duration::from_secs(60)),
        ("new.png", at + Duration::from_secs(60)),
    ] {
        std::fs::write(dir.join(name), b"png").unwrap();
        touch(&dir.join(name), mtime);
    }
    (id.to_string(), file.to_string_lossy().to_string())
}

/// The ledger of a clean that saw `old.png` and `new.png` of `ids` linked
/// by their own notes, as they are now.
async fn once_linked_files(db: &Db, rows: &[&(String, String)]) {
    let mut ledger = Ledger::default();
    for (id, file) in rows {
        let dir = attachments_dir_for(Path::new(file), id);
        for name in ["old.png", "new.png"] {
            if let Some(file) = FileId::of(&dir.join(name)) {
                ledger.linked.insert(file_key(id, name), file);
            }
        }
    }
    settings::set_json(db, LEDGER_KEY, &ledger).await.unwrap();
}

fn pairs(list: &[OrphanAttachment]) -> Vec<(&str, &str)> {
    list.iter()
        .map(|o| (o.note_id.as_str(), o.name.as_str()))
        .collect()
}

/// A4-08: a file newer than its note may be linked by an edit not saved
/// yet; it is neither listed nor removed.
#[tokio::test]
async fn the_gc_keeps_a_file_newer_than_its_note() {
    let states = crate::testing::States::new().await;
    let docs = documents_dir(&states.core.app_data_dir);
    let row = note(&docs, "n1", b"no links");
    row_of(&states, &row).await;
    once_linked_files(&states.core.db, &[&row]).await;

    let orphans = collect_orphans(
        &states.core.db,
        &states.core.app_data_dir,
        std::slice::from_ref(&row),
        true,
    )
    .await
    .unwrap();
    assert_eq!(pairs(&orphans), [("n1", "old.png")]);
    let dir = docs.join("attachments/n1");
    assert!(!dir.join("old.png").exists());
    assert!(dir.join("new.png").exists());
}

/// SYNCROWS-11: a note whose file cannot be read is not an empty body:
/// none of its attachments is removed.
#[tokio::test]
async fn the_gc_removes_nothing_of_a_note_it_could_not_read() {
    let states = crate::testing::States::new().await;
    let docs = documents_dir(&states.core.app_data_dir);
    // Not UTF-8: the file is there and its body cannot be read.
    let unreadable = note(&docs, "n1", &[0xff, 0xfe, 0x00]);
    let gone = note(&docs, "n2", b"no links");
    row_of(&states, &unreadable).await;
    row_of(&states, &gone).await;
    once_linked_files(&states.core.db, &[&unreadable, &gone]).await;
    std::fs::remove_file(&gone.1).unwrap();

    let orphans = collect_orphans(
        &states.core.db,
        &states.core.app_data_dir,
        &[unreadable, gone],
        true,
    )
    .await
    .unwrap();
    assert!(orphans.is_empty(), "{orphans:?}");
    for id in ["n1", "n2"] {
        let dir = docs.join("attachments").join(id);
        assert!(dir.join("old.png").exists() && dir.join("new.png").exists());
    }
}

/// The manual clean lists only files the ledger saw linked by their own
/// note: a file of the note's list is not listed, nor one a version of
/// the history links (the history is no evidence), nor one the unsaved
/// draft links; once the draft is gone that one is.
#[tokio::test]
async fn the_gc_lists_only_files_removed_from_the_text() {
    let states = crate::testing::States::new().await;
    let docs = documents_dir(&states.core.app_data_dir);
    let list = note(&docs, "n1", b"no links");
    let versioned = note(&docs, "n2", b"no links");
    let drafted = note(&docs, "n3", b"no links");
    for row in [&list, &versioned, &drafted] {
        row_of(&states, row).await;
    }
    crate::history::history_snapshot("n2", "n2", &link("n2"), "save", None, &states.core.db)
        .await
        .unwrap();
    let draft = draft_file_path(&states.core.app_data_dir, "n3").unwrap();
    std::fs::write(&draft, link("n3")).unwrap();
    once_linked_files(&states.core.db, &[&drafted]).await;
    let rows = [list, versioned, drafted];

    let listed = collect_orphans(&states.core.db, &states.core.app_data_dir, &rows, false)
        .await
        .unwrap();
    assert!(listed.is_empty(), "{listed:?}");

    std::fs::remove_file(&draft).unwrap();
    let removed = collect_orphans(&states.core.db, &states.core.app_data_dir, &rows, true)
        .await
        .unwrap();
    assert_eq!(pairs(&removed), [("n3", "old.png")]);
    assert!(docs.join("attachments/n1/old.png").exists());
    assert!(docs.join("attachments/n2/old.png").exists());
    assert!(!docs.join("attachments/n3/old.png").exists());
}

// ── The automatic clean ──────────────────────────────────────────────────

const T0: u64 = 1_800_000_000_000;
const LINK: &str = "![](attachments/{id}/old.png)";

fn day(n: u64) -> u64 {
    T0 + n * DAY_MS
}

/// A note of `body` with `old.png` and `new.png` (see `note`), with its
/// row; `deleted` puts it in the trash. Returns its attachment folder.
async fn row_note(
    states: &crate::testing::States,
    id: &str,
    body: &[u8],
    deleted: bool,
) -> PathBuf {
    let docs = documents_dir(&states.core.app_data_dir);
    let row = note(&docs, id, body);
    row_of(states, &row).await;
    if deleted {
        sqlx::query("UPDATE notes SET deleted = 1 WHERE id = ?")
            .bind(&row.0)
            .execute(&states.core.db)
            .await
            .unwrap();
    }
    attachments_dir_for(Path::new(&row.1), &row.0)
}

/// The row of a note `note` made.
async fn row_of(states: &crate::testing::States, (id, file): &(String, String)) {
    sqlx::query(
        "INSERT INTO notes (id, title, file_path, created_at, updated_at)
         VALUES (?, ?, ?, '2026-01-01', '2026-01-01')",
    )
    .bind(id)
    .bind(id)
    .bind(file)
    .execute(&states.core.db)
    .await
    .unwrap();
}

/// A new body for the note, its time kept (the files stay as old).
fn rewrite(states: &crate::testing::States, id: &str, body: &str) {
    let file = documents_dir(&states.core.app_data_dir).join(format!("{id}.md"));
    let at = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::fs::write(&file, body).unwrap();
    touch(&file, at);
}

fn link(id: &str) -> String {
    LINK.replace("{id}", id)
}

/// A clean cycle of sync ended at `at` (ms): what `pulled_lately` reads.
pub(crate) async fn cycle_ended(db: &Db, at: u64) {
    let at = chrono::DateTime::from_timestamp_millis(at as i64).unwrap();
    settings::set(db, LAST_CLEAN_CYCLE_KEY, &at.to_rfc3339())
        .await
        .unwrap();
}

/// A run of the clean after a clean cycle that ended a minute before.
async fn clean(states: &crate::testing::States, now: u64) -> Option<AutoClean> {
    cycle_ended(&states.core.db, now - 60_000).await;
    auto_clean(
        &states.core.db,
        &states.core.app_data_dir,
        &states.sync.file_hashes,
        now,
    )
    .await
    .unwrap()
}

async fn ledger(states: &crate::testing::States) -> Ledger {
    Ledger::load(&states.core.db).await
}

fn names(list: &[OrphanAttachment]) -> Vec<&str> {
    list.iter().map(|o| o.name.as_str()).collect()
}

/// A file removed from the text goes seven days after the run that saw
/// it removed, not at six; a file newer than its note is never counted.
#[tokio::test]
async fn the_clean_removes_a_file_removed_from_the_text_after_seven_days() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;

    let first = clean(&states, day(0)).await.expect("the first run");
    assert!(first.removed.is_empty() && first.waiting == 0);
    assert_eq!(
        ledger(&states).await.linked.get("n1/old.png"),
        FileId::of(&dir.join("old.png")).as_ref()
    );
    assert!(
        clean(&states, day(0) + DAY_MS - 1).await.is_none(),
        "once a day"
    );

    rewrite(&states, "n1", "no links");
    assert_eq!(clean(&states, day(1)).await.unwrap().waiting, 1);
    assert_eq!(
        ledger(&states)
            .await
            .first_seen
            .get("n1/old.png")
            .map(|w| w.since_ms),
        Some(day(1))
    );
    assert!(clean(&states, day(7)).await.unwrap().removed.is_empty());
    assert!(dir.join("old.png").exists());

    let eighth = clean(&states, day(8)).await.unwrap();
    assert_eq!(names(&eighth.removed), ["old.png"]);
    assert!(eighth.retired.is_empty());
    assert!(!dir.join("old.png").exists());
    assert!(dir.join("new.png").exists(), "newer than its note");
    let after = ledger(&states).await;
    assert!(after.first_seen.is_empty() && after.linked.is_empty());
}

/// A file no text ever linked (a shared file, a document picked on a
/// phone) is of the note's list: never counted, never removed.
#[tokio::test]
async fn a_file_no_text_ever_linked_stays() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", b"no links", false).await;

    for n in [0, 7, 14, 30] {
        let run = clean(&states, day(n)).await.unwrap();
        assert!(run.removed.is_empty() && run.retired.is_empty() && run.waiting == 0);
    }
    assert!(dir.join("old.png").exists() && dir.join("new.png").exists());
}

/// A file linked again is forgotten: removed once more, its days start
/// from that run.
#[tokio::test]
async fn a_file_linked_again_is_forgotten() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;

    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n1", "no links");
    assert_eq!(clean(&states, day(1)).await.unwrap().waiting, 1);
    rewrite(&states, "n1", &link("n1"));
    assert_eq!(clean(&states, day(2)).await.unwrap().waiting, 0);
    assert!(ledger(&states).await.first_seen.is_empty());

    rewrite(&states, "n1", "no links");
    clean(&states, day(3)).await.unwrap();
    assert!(clean(&states, day(9)).await.unwrap().removed.is_empty());
    assert!(dir.join("old.png").exists());
    assert_eq!(clean(&states, day(10)).await.unwrap().removed.len(), 1);
    assert!(!dir.join("old.png").exists());
}

/// The unsaved draft links as the body does; a note in the trash keeps
/// the files its body links; a note that cannot be read keeps all, and
/// what the clean knew of it.
#[tokio::test]
async fn the_draft_the_trash_and_an_unread_note_keep_their_files() {
    let states = crate::testing::States::new().await;
    let drafted = row_note(&states, "n1", b"no links", false).await;
    let draft = draft_file_path(&states.core.app_data_dir, "n1").unwrap();
    std::fs::write(&draft, link("n1")).unwrap();
    let trashed = row_note(&states, "n3", link("n3").as_bytes(), true).await;
    let unread = row_note(&states, "n4", link("n4").as_bytes(), false).await;

    clean(&states, day(0)).await.unwrap();
    // Not UTF-8 from now on: the file is there and cannot be read.
    let n4 = documents_dir(&states.core.app_data_dir).join("n4.md");
    let at = std::fs::metadata(&n4).unwrap().modified().unwrap();
    std::fs::write(&n4, [0xff, 0xfe, 0x00]).unwrap();
    touch(&n4, at);
    for n in [1, 8, 15] {
        let run = clean(&states, day(n)).await.unwrap();
        assert!(run.removed.is_empty() && run.retired.is_empty(), "{run:?}");
    }
    for dir in [&drafted, &trashed, &unread] {
        assert!(dir.join("old.png").exists(), "{}", dir.display());
    }
    assert!(ledger(&states).await.linked.contains_key("n4/old.png"));

    // The draft discarded: the file was removed from the text. While n4
    // is not read it is retired (it stays here), once n4 is read deleted.
    std::fs::remove_file(&draft).unwrap();
    clean(&states, day(16)).await.unwrap();
    let run = clean(&states, day(23)).await.unwrap();
    assert!(run.removed.is_empty());
    assert_eq!(pairs(&run.retired), [("n1", "old.png")]);
    assert!(drafted.join("old.png").exists());
    std::fs::write(&n4, link("n4")).unwrap();
    touch(&n4, at);
    let run = clean(&states, day(24)).await.unwrap();
    assert_eq!(pairs(&run.removed), [("n1", "old.png")]);
    assert!(!drafted.join("old.png").exists());
}

/// A file a version of the history links is retired after its seven
/// days, not deleted: the collect sends its tombstone and the file
/// stays for the history.
#[tokio::test]
async fn a_file_a_version_links_is_retired_not_deleted() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;
    crate::history::history_snapshot("n1", "n1", &link("n1"), "save", None, &states.core.db)
        .await
        .unwrap();

    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n1", "no links");
    clean(&states, day(1)).await.unwrap();
    assert!(clean(&states, day(7)).await.unwrap().retired.is_empty());
    let run = clean(&states, day(8)).await.unwrap();
    assert_eq!(names(&run.retired), ["old.png"]);
    assert!(run.removed.is_empty());
    assert_eq!(
        run.retire_keys(),
        HashSet::from([("n1".to_string(), "old.png".to_string())])
    );
    assert!(dir.join("old.png").exists());
}

/// Point 5: a history that cannot be read is no evidence and deletes
/// nothing. A file no own text ever linked stays though only the broken
/// history could say; a file removed from its text is retired (kept here),
/// never deleted, while the history is not read.
#[tokio::test]
async fn an_unreadable_history_makes_no_evidence_and_deletes_nothing() {
    let states = crate::testing::States::new().await;
    let never = row_note(&states, "n1", b"no links", false).await;
    let removed = row_note(&states, "n2", link("n2").as_bytes(), false).await;
    for id in ["n1", "n2"] {
        crate::history::history_snapshot(id, id, &link(id), "save", None, &states.core.db)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE note_history SET content = x'00ff00'")
        .execute(&states.core.db)
        .await
        .unwrap();

    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n2", "no links");
    clean(&states, day(1)).await.unwrap();
    let run = clean(&states, day(8)).await.unwrap();
    assert!(run.removed.is_empty(), "{run:?}");
    assert_eq!(pairs(&run.retired), [("n2", "old.png")]);
    assert!(never.join("old.png").exists());
    assert!(removed.join("old.png").exists());
    assert!(!ledger(&states).await.first_seen.contains_key("n1/old.png"));
}

/// Point 2: the evidence is of that very file. A new file put under the
/// name of one the note once linked (other size, other time) is another
/// file: never counted, never removed.
#[tokio::test]
async fn a_new_file_under_a_name_once_linked_stays() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;
    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n1", "no links");

    let path = dir.join("old.png");
    let at = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, b"another picture").unwrap();
    touch(&path, at - Duration::from_secs(5));
    for n in [1, 8, 15, 30] {
        let run = clean(&states, day(n)).await.unwrap();
        assert!(run.removed.is_empty() && run.retired.is_empty() && run.waiting == 0);
    }
    assert!(path.exists());
}

/// Point 1: a file of one note another note links is linked: the clean of
/// its own note leaves it, and the manual clean does not list it.
#[tokio::test]
async fn a_file_another_note_links_stays() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;
    row_note(&states, "n2", link("n1").as_bytes(), false).await;

    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n1", "no links");
    for n in [1, 8, 15] {
        let run = clean(&states, day(n)).await.unwrap();
        assert!(run.removed.is_empty() && run.retired.is_empty() && run.waiting == 0);
    }
    assert!(dir.join("old.png").exists());
    let docs = documents_dir(&states.core.app_data_dir);
    let row = (
        "n1".to_string(),
        docs.join("n1.md").to_string_lossy().to_string(),
    );
    let listed = collect_orphans(&states.core.db, &states.core.app_data_dir, &[row], false)
        .await
        .unwrap();
    assert!(listed.is_empty(), "{listed:?}");

    // Removed from the other note too: the file starts its days.
    rewrite(&states, "n2", "no links");
    assert_eq!(clean(&states, day(16)).await.unwrap().waiting, 1);
}

/// Point 1b: the forms a text may spell a link in, all loose.
#[test]
fn every_spelling_of_a_link_counts() {
    let linked = |text: &str, name: &str| text_links(text, "n1", name);
    for text in [
        "![](attachments/n1/a.pdf)",
        "[a](attachments/n1/a.pdf#page=3)",
        "attachments/n1/a.pdf?x=1",
        "see attachments/n1/a.pdf, then",
        "see attachments/n1/a.pdf.",
        "attachments/n1/a.pdf\tnext",
        "attachments/n1/a.pdf\r\n",
        "<img src=\"asset://localhost/%2Fdata%2Fattachments%2Fn1%2Fa.pdf\">",
        "attachments%2fn1%2fA.PDF",
        "attachments%252Fn1%252Fa.pdf",
        "attachments\\n1\\a.pdf",
    ] {
        assert!(linked(text, "a.pdf"), "{text}");
    }
    for text in [
        "attachments/n1/a.pdf.bak",
        "attachments/n1/a.pdfx",
        "attachments/n1/a.pdf-2",
        "attachments/n2/a.pdf",
        "attachments/n1/",
    ] {
        assert!(!linked(text, "a.pdf"), "{text}");
    }
    // A name with a space: raw, encoded once, and its `%` encoded again.
    for text in [
        "attachments/n1/a b.png)",
        "attachments/n1/a%20b.png)",
        "attachments%2Fn1%2Fa%2520b.png\"",
    ] {
        assert!(linked(text, "a b.png"), "{text}");
    }
}

/// A clock that went back does not remove early: a first sight later
/// than now starts the days again now.
#[tokio::test]
async fn a_clock_gone_back_does_not_remove_early() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;

    clean(&states, day(29)).await.unwrap();
    rewrite(&states, "n1", "no links");
    // Seen removed by a clock a month ahead, then the clock is right.
    clean(&states, day(30)).await.unwrap();
    let back = clean(&states, day(0))
        .await
        .expect("a clock gone back runs");
    assert!(back.removed.is_empty());
    assert_eq!(
        ledger(&states)
            .await
            .first_seen
            .get("n1/old.png")
            .map(|w| w.since_ms),
        Some(day(0))
    );
    assert!(clean(&states, day(6)).await.unwrap().removed.is_empty());
    assert!(dir.join("old.png").exists());
    assert_eq!(clean(&states, day(7)).await.unwrap().removed.len(), 1);
}

/// Point 6: the clean judges by the texts the last clean cycle pulled
/// (`sync_last_clean_cycle`): with none in the last hour, none in the
/// future beyond a few minutes, or none ever, it waits, its ledger
/// untouched. A cycle that ended, but not clean (`sync_last_run` alone),
/// does not count.
#[tokio::test]
async fn the_clean_waits_for_a_fresh_clean_cycle() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;
    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n1", "no links");
    clean(&states, day(1)).await.unwrap();
    let before = serde_json::to_string(&ledger(&states).await).unwrap();
    async fn run(states: &crate::testing::States) -> CmdResult<Option<AutoClean>> {
        let hashes = &states.sync.file_hashes;
        auto_clean(&states.core.db, &states.core.app_data_dir, hashes, day(9)).await
    }

    settings::delete(&states.core.db, LAST_CLEAN_CYCLE_KEY)
        .await
        .unwrap();
    let ran = chrono::DateTime::from_timestamp_millis(day(9) as i64 - 60_000).unwrap();
    settings::set(&states.core.db, "sync_last_run", &ran.to_rfc3339())
        .await
        .unwrap();
    assert!(run(&states).await.unwrap().is_none(), "no clean cycle ever");
    cycle_ended(&states.core.db, day(9) - PULL_FRESH_MS - 1).await;
    assert!(run(&states).await.unwrap().is_none(), "a pull too old");
    cycle_ended(&states.core.db, day(9) + PULL_SKEW_MS + 1).await;
    assert!(
        run(&states).await.unwrap().is_none(),
        "a pull in the future"
    );
    assert_eq!(
        serde_json::to_string(&ledger(&states).await).unwrap(),
        before
    );
    assert!(dir.join("old.png").exists());

    cycle_ended(&states.core.db, day(9) - PULL_FRESH_MS).await;
    let fresh = run(&states).await.unwrap().expect("a pull an hour old");
    assert_eq!(names(&fresh.removed), ["old.png"]);
    assert!(!dir.join("old.png").exists());
}

/// A device that syncs every six hours judges by a pull up to six hours
/// and ten minutes old; with no interval set, the hour.
#[tokio::test]
async fn the_window_of_a_fresh_pull_follows_the_interval_of_sync() {
    let states = crate::testing::States::new().await;
    let db = &states.core.db;
    let now = day(9);
    let minute = 60_000;

    cycle_ended(db, now - 61 * minute).await;
    assert!(!pulled_lately(db, now).await, "no interval set: the hour");

    settings::set(db, "sync_interval_sec", "21600")
        .await
        .unwrap();
    cycle_ended(db, now - (6 * 60 + 5) * minute).await;
    assert!(pulled_lately(db, now).await, "6 h 5 min");
    cycle_ended(db, now - (6 * 60 + 11) * minute).await;
    assert!(!pulled_lately(db, now).await, "6 h 11 min");

    settings::set(db, "sync_interval_sec", "a day")
        .await
        .unwrap();
    cycle_ended(db, now - 61 * minute).await;
    assert!(!pulled_lately(db, now).await, "not a number: the hour");
}

// ── What the user sees and keeps ─────────────────────────────────────────

/// Point 4: the list gives the time a file counting its days goes; a file
/// the user keeps (`note_attachment_keep`) shows none and is never taken,
/// by the automatic clean or by the manual one.
#[tokio::test]
async fn a_kept_file_is_never_cleaned_and_shows_no_removal_time() {
    use tauri::Manager;
    let (app, _dir) = crate::testing::app().await;
    let core = app.state::<Core>();
    let db = &core.db;
    let docs = documents_dir(&core.app_data_dir);
    let row = note(&docs, "n1", link("n1").as_bytes());
    sqlx::query(
        "INSERT INTO notes (id, title, file_path, created_at, updated_at)
         VALUES ('n1', 'n1', ?, '2026-01-01', '2026-01-01')",
    )
    .bind(&row.1)
    .execute(db)
    .await
    .unwrap();
    let hashes = veydan_sync_host::HashCache::default();
    let run = |now: u64| {
        let hashes = &hashes;
        let core = &core;
        async move {
            cycle_ended(&core.db, now - 60_000).await;
            auto_clean(&core.db, &core.app_data_dir, hashes, now)
                .await
                .unwrap()
                .unwrap()
        }
    };
    let removal = |list: &[crate::attachments::NoteAttachment]| {
        list.iter()
            .find(|a| a.name == "old.png")
            .map(|a| a.auto_remove_at_ms)
    };

    run(day(0)).await;
    let list = crate::attachments::note_attachment_list("n1".into(), core.clone())
        .await
        .unwrap();
    assert_eq!(removal(&list), Some(None), "linked: no removal time");

    std::fs::write(&row.1, "no links").unwrap();
    touch(
        Path::new(&row.1),
        SystemTime::now() - Duration::from_secs(3600),
    );
    assert_eq!(run(day(1)).await.waiting, 1);
    let list = crate::attachments::note_attachment_list("n1".into(), core.clone())
        .await
        .unwrap();
    assert_eq!(removal(&list), Some(Some(day(8))), "counting its days");

    crate::attachments::note_attachment_keep("n1".into(), "old.png".into(), core.clone())
        .await
        .unwrap();
    let list = crate::attachments::note_attachment_list("n1".into(), core.clone())
        .await
        .unwrap();
    assert_eq!(removal(&list), Some(None), "kept: no removal time");
    for n in [8, 15, 30] {
        let run = run(day(n)).await;
        assert!(run.removed.is_empty() && run.retired.is_empty() && run.waiting == 0);
    }
    let listed = collect_orphans(db, &core.app_data_dir, std::slice::from_ref(&row), true)
        .await
        .unwrap();
    assert!(listed.is_empty(), "{listed:?}");
    let path = docs.join("attachments/n1/old.png");
    assert!(path.exists());
    assert_eq!(
        load_kept(db).await.get("n1/old.png"),
        FileId::of(&path).as_ref()
    );

    assert!(crate::attachments::note_attachment_keep(
        "n1".into(),
        "missing.png".into(),
        core.clone()
    )
    .await
    .is_err());
}

/// Point 2: while a note cannot be read, nothing is deleted here: its text
/// may link a file of any note. The file removed from its own text is
/// retired after its days (it stays here), not deleted.
#[tokio::test]
async fn nothing_is_deleted_while_a_note_is_not_read() {
    let states = crate::testing::States::new().await;
    let dir = row_note(&states, "n1", link("n1").as_bytes(), false).await;
    row_note(&states, "n2", link("n1").as_bytes(), false).await;
    clean(&states, day(0)).await.unwrap();
    rewrite(&states, "n1", "no links");
    // n2 still links the file on disk, and cannot be read.
    let n2 = documents_dir(&states.core.app_data_dir).join("n2.md");
    let at = std::fs::metadata(&n2).unwrap().modified().unwrap();
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend_from_slice(link("n1").as_bytes());
    std::fs::write(&n2, bytes).unwrap();
    touch(&n2, at);

    assert_eq!(clean(&states, day(1)).await.unwrap().waiting, 1);
    let run = clean(&states, day(8)).await.unwrap();
    assert!(run.removed.is_empty(), "{run:?}");
    assert_eq!(pairs(&run.retired), [("n1", "old.png")]);
    assert!(dir.join("old.png").exists());
}

/// Point 3: the texts are read again only when a note changed: two loads
/// with nothing changed give the same read; a draft written, or a body
/// rewritten with its time put back, is read anew.
#[tokio::test]
async fn the_texts_are_read_again_only_when_a_note_changed() {
    let states = crate::testing::States::new().await;
    let db = &states.core.db;
    let data = &states.core.app_data_dir;
    row_note(&states, "n1", link("n1").as_bytes(), false).await;
    let first = Refs::load(db, data).await.unwrap();
    let second = Refs::load(db, data).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second), "nothing changed");
    assert!(first.linked("n1", "old.png", false));

    let draft = draft_file_path(data, "n1").unwrap();
    std::fs::write(&draft, "![](attachments/n1/new.png)").unwrap();
    let drafted = Refs::load(db, data).await.unwrap();
    assert!(!Arc::ptr_eq(&first, &drafted), "a draft written");
    assert!(drafted.linked("n1", "new.png", false));
    assert!(Arc::ptr_eq(&drafted, &Refs::load(db, data).await.unwrap()));

    std::fs::remove_file(&draft).unwrap();
    rewrite(&states, "n1", "![](attachments/n1/odd.png)");
    let rewritten = Refs::load(db, data).await.unwrap();
    assert!(
        rewritten.linked("n1", "odd.png", false),
        "the body read again"
    );
    assert!(!rewritten.linked("n1", "new.png", false), "the draft gone");
}

/// Point 4a: the manual clean lists only what it deleted: a file it could
/// not remove is not listed.
#[cfg(unix)]
#[tokio::test]
async fn the_gc_lists_only_what_it_deleted() {
    use std::os::unix::fs::PermissionsExt;
    let states = crate::testing::States::new().await;
    let docs = documents_dir(&states.core.app_data_dir);
    let row = note(&docs, "n1", b"no links");
    row_of(&states, &row).await;
    once_linked_files(&states.core.db, &[&row]).await;
    let dir = docs.join("attachments/n1");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let listed = collect_orphans(
        &states.core.db,
        &states.core.app_data_dir,
        std::slice::from_ref(&row),
        true,
    )
    .await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(listed.unwrap().is_empty());
    assert!(dir.join("old.png").exists());
    let dry = collect_orphans(
        &states.core.db,
        &states.core.app_data_dir,
        std::slice::from_ref(&row),
        false,
    )
    .await
    .unwrap();
    assert_eq!(pairs(&dry), [("n1", "old.png")], "listed without deleting");
}
