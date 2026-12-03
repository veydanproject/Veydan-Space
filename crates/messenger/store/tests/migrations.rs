// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The migrations a release carried never change.
//!
//! `sqlx::migrate!` keeps the checksum of every migration it ran and
//! refuses to open a database whose migration of the same number now has
//! another: `Store::open` fails and the messenger of the app never starts,
//! at every launch, with nothing the user can do. So a migration, once in
//! a release, is never edited; a change of the schema is a new file. The
//! list `migrations.sha256` beside the folder holds the hash of every
//! file, and a new file needs its line there, so the list is kept.

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

/// The hash of a file as the list holds it. Line ends are taken as `\n`,
/// so a checkout that turned them into `\r\n` reads the same.
fn hash(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[test]
fn released_migrations_never_change() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = std::fs::read_to_string(root.join("migrations.sha256")).expect("migrations.sha256 beside the folder");
    let mut listed = BTreeMap::new();
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (sum, name) = line.split_once("  ").unwrap_or_else(|| panic!("a line of migrations.sha256 is not `<sha256>  <file>`: {line}"));
        assert!(listed.insert(name.to_string(), sum.to_string()).is_none(), "{name} is listed twice");
    }

    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(root.join("migrations")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "sql") {
            let name = format!("migrations/{}", path.file_name().unwrap().to_string_lossy());
            files.insert(name, hash(&std::fs::read(&path).unwrap()));
        }
    }

    let mut problems = Vec::new();
    for (name, sum) in &listed {
        match files.get(name) {
            None => problems.push(format!(
                "{name} is gone: a database that ran it does not open without it (sqlx: previously applied but missing)"
            )),
            Some(now) if now != sum => problems.push(format!(
                "{name} was edited: a released migration never changes, add a new file instead \
                 (only one no release carried yet may change, with its line: {now}  {name})"
            )),
            Some(_) => {}
        }
    }
    for (name, sum) in files.iter().filter(|(name, _)| !listed.contains_key(*name)) {
        problems.push(format!("{name} is new: add its line to migrations.sha256: {sum}  {name}"));
    }
    assert!(problems.is_empty(), "migrations.sha256:\n{}", problems.join("\n"));
    assert!(listed.len() >= 50, "001-050 are those of space-v5.2.3 and chat-v5.2.3");
}
