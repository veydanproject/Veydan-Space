// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Table rows as sync entities. One implementation serves every registered
//! table: the synced columns of a row travel inline as a JSON object, local
//! changes are found by hashing that object, and the newer remote row wins
//! (LWW by HLC). What one type does differently is a hook of its
//! registration ([`crate::Hooks`]); nothing here names a table of a module.
//!
//! Op payload: `{ "<column>": <value>, .., "<link key>": [<id>..] }`.
//! A delete op carries an empty payload.

use crate::registry::{Delete, Deletion, LinkSpec, Table, Twin, Upsert};
use crate::state::{load_row_state, load_row_states, save_row_state, took, RowSyncState};
use crate::Host;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::sqlite::SqliteArguments;
use sqlx::{query::Query, AssertSqlSafe, Pool, Sqlite};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use veydan_core::{settings, AppError, CmdResult, Core};
use veydan_sync::{sha256_hex, Hlc, HlcClock, Op};

pub const EVENT_CHANGED: &str = "sync://data-changed";

/// Ids are UUIDs, setting keys or the literal `default`; nothing else is accepted.
/// The colon stays for the ids of `label` (`kind:id`); an id of dots alone
/// (`.`, `..`) is refused: a hook that joins the id to a folder would climb.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        && !id.chars().all(|c| c == '.')
}

// ── Reading rows ─────────────────────────────────────────────────────────────

/// `SELECT pk, json_object('c', c, ..) FROM table`: SQLite keeps the column types.
fn select_sql(table: &Table) -> String {
    select_columns(table, table.spec.columns)
}

/// The same over `columns`, which may be a set the table synced before.
fn select_columns(table: &Table, columns: &[&str]) -> String {
    let spec = &table.spec;
    let pairs: Vec<String> = columns.iter().map(|c| format!("'{c}', {c}")).collect();
    let mut sql = format!(
        "SELECT {}, json_object({}) FROM {}",
        spec.pk,
        pairs.join(", "),
        spec.table
    );
    if let Some(f) = table.filter() {
        sql.push_str(" WHERE ");
        sql.push_str(f);
    }
    sql
}

/// Child ids per parent for a link table, one query.
async fn link_map(
    db: &Pool<Sqlite>,
    link: &LinkSpec,
    parent: Option<&str>,
) -> CmdResult<HashMap<String, Vec<String>>> {
    let mut sql = format!(
        "SELECT {}, {} FROM {}",
        link.parent_col, link.child_col, link.table
    );
    if parent.is_some() {
        sql.push_str(&format!(" WHERE {} = ?", link.parent_col));
    }
    sql.push_str(&format!(
        " ORDER BY {}, {}",
        link.parent_col, link.child_col
    ));
    let mut q = sqlx::query_as::<_, (String, String)>(AssertSqlSafe(sql));
    if let Some(p) = parent {
        q = q.bind(p.to_string());
    }
    let rows = q.fetch_all(db).await.map_err(AppError::db)?;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for (p, c) in rows {
        map.entry(p).or_default().push(c);
    }
    Ok(map)
}

fn parse_object(json: &str) -> Map<String, Value> {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Rows matching `select` with the arrays of `links` folded in, as `(id, payload)`.
async fn read_payloads(
    db: &Pool<Sqlite>,
    select: String,
    links: &[&LinkSpec],
    id: Option<&str>,
) -> CmdResult<Vec<(String, Value)>> {
    let mut q = sqlx::query_as::<_, (String, String)>(AssertSqlSafe(select));
    if let Some(id) = id {
        q = q.bind(id.to_string());
    }
    let rows = q.fetch_all(db).await.map_err(AppError::db)?;
    let mut maps: Vec<(&LinkSpec, HashMap<String, Vec<String>>)> = Vec::new();
    for link in links {
        maps.push((link, link_map(db, link, id).await?));
    }
    Ok(rows
        .into_iter()
        .map(|(row_id, json)| {
            let mut payload = parse_object(&json);
            for (link, map) in &maps {
                let ids = map.get(&row_id).cloned().unwrap_or_default();
                payload.insert(
                    link.key.into(),
                    serde_json::to_value(ids).unwrap_or_default(),
                );
            }
            (row_id, Value::Object(payload))
        })
        .collect())
}

/// Every synced row of a table.
pub async fn read_rows(db: &Pool<Sqlite>, table: &Table) -> CmdResult<Vec<(String, Value)>> {
    read_payloads(db, select_sql(table), &all_links(table), None).await
}

fn all_links(table: &Table) -> Vec<&LinkSpec> {
    table.spec.links.iter().collect()
}

pub async fn read_row(db: &Pool<Sqlite>, table: &Table, id: &str) -> CmdResult<Option<Value>> {
    let sql = format!(
        "{} {} {} = ?",
        select_sql(table),
        if table.filter().is_some() {
            "AND"
        } else {
            "WHERE"
        },
        table.spec.pk
    );
    Ok(read_payloads(db, sql, &all_links(table), Some(id))
        .await?
        .pop()
        .map(|(_, v)| v))
}

/// serde_json sorts object keys, so equal rows hash equal.
pub(crate) fn payload_hash(payload: &Value) -> String {
    sha256_hex(payload.to_string().as_bytes())
}

// ── The shape of a row ───────────────────────────────────────────────────────

/// The local setting that names the shape the states of `entity` were hashed by.
fn shape_key(entity: &str) -> String {
    format!("sync_row_shape:{entity}")
}

/// What the hash of a row is made of: the synced columns and the link keys,
/// each sorted, as `col,col;key,key`.
fn row_shape(table: &Table) -> String {
    let mut columns: Vec<&str> = table.spec.columns.to_vec();
    columns.sort_unstable();
    let mut keys: Vec<&str> = table.spec.links.iter().map(|l| l.key).collect();
    keys.sort_unstable();
    format!("{};{}", columns.join(","), keys.join(","))
}

/// The columns and links to read the rows by `shape`; `None` when the rows
/// cannot be read so: a name that is not an identifier, a link this build
/// does not know how to read.
fn shape_parts<'a>(table: &'a Table, shape: &'a str) -> Option<(Vec<&'a str>, Vec<&'a LinkSpec>)> {
    let (columns, keys) = shape.split_once(';')?;
    let names = |list: &'a str| list.split(',').filter(|n| !n.is_empty());
    let columns: Vec<&str> = names(columns).collect();
    if !columns
        .iter()
        .all(|c| c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
    {
        return None;
    }
    let links = names(keys)
        .map(|key| table.spec.links.iter().find(|l| l.key == key))
        .collect::<Option<Vec<_>>>()?;
    Some((columns, links))
}

/// The states of a table hold the hash of each row by the columns and link
/// keys it synced then. A build that syncs another set (a new column) would
/// see every row as changed and publish all of them with new HLCs, over the
/// edits of the devices that did not update yet. So when the set differs from
/// the one kept, a state whose row still hashes as its `synced_hash` by the
/// old set takes the hash by the new one without an op: a new column with a
/// default changes nothing; a row changed since goes out as before. The set
/// is local and kept per entity; the vault format (spec 9.5) does not change.
///
/// The quiet column of the table (`Hooks::quiet`), when the old set had
/// none such, is hashed at its default, 0, whatever the row holds: this
/// device may have written it since the build that knows it started and
/// before this first collect (the lock is told who holds its recovery at
/// the first unlock), nothing else of the row changed, and a hash taken
/// with the 1 in it would leave no difference — the word would never be
/// published. Hashed at 0, the row differs by that column alone and goes
/// out after the apply of the cycle, as any word of that column (review of
/// pq/fork, round 3, A).
async fn adopt_row_shape(db: &Pool<Sqlite>, table: &Table) -> CmdResult<()> {
    let entity = table.spec.entity;
    let key = shape_key(entity);
    let shape = row_shape(table);
    let kept = settings::get(db, &key).await;
    if kept.as_deref() == Some(shape.as_str()) {
        return Ok(());
    }
    // No set kept: the states were hashed by this build's set.
    if let Some(old) = kept.as_deref() {
        match shape_parts(table, old) {
            Some((columns, links)) => {
                let quiet = table.hooks.quiet.filter(|quiet| !columns.contains(quiet));
                match read_payloads(db, select_columns(table, &columns), &links, None).await {
                    Ok(before) => rehash_unchanged(db, table, before, quiet).await?,
                    Err(e) => eprintln!("sync: {entity} cannot be read as it synced before: {e}"),
                }
            }
            None => eprintln!("sync: {entity} cannot be read as it synced before ({old})"),
        }
    }
    settings::set(db, &key, &shape).await
}

/// The new hash for each state whose row `before` (read by the old set)
/// still matches what was synced; `quiet`: the quiet column of the table
/// that the old set did not have, hashed at its default.
async fn rehash_unchanged(
    db: &Pool<Sqlite>,
    table: &Table,
    before: Vec<(String, Value)>,
    quiet: Option<&'static str>,
) -> CmdResult<()> {
    let before: HashMap<String, String> = before
        .into_iter()
        .map(|(id, payload)| (id, payload_hash(&payload)))
        .collect();
    let now: HashMap<String, String> = read_rows(db, table)
        .await?
        .into_iter()
        .map(|(id, payload)| match quiet {
            Some(column) => (id, payload_hash(&with_quiet(&payload, column, 0))),
            None => (id, payload_hash(&payload)),
        })
        .collect();
    for (id, mut st) in load_row_states(db, table.spec.entity).await? {
        if st.deleted || before.get(&id) != Some(&st.synced_hash) {
            continue;
        }
        if let Some(hash) = now.get(&id).filter(|h| **h != st.synced_hash) {
            st.synced_hash = hash.clone();
            save_row_state(db, &st).await?;
        }
    }
    Ok(())
}

// ── The quiet column ─────────────────────────────────────────────────────────

/// Before the collect of a cycle (review of pq/fork, round 4, G): a quiet
/// column (`Hooks::quiet`) that the set of columns kept for a table does
/// not have is new to this build, and the build before it dropped the
/// column from every op it applied (`known_columns`) while its head moved
/// past the op. The word of another device — «the account holds the
/// recovery» — is in the logs then and not in the row, and nothing reads
/// an op below the head again: a product without the Cloud module (Pass,
/// Notes), which only this word tells, went on issuing words of the lock
/// after it was updated. So the rows of that type are read again from the
/// start of every log (`state::reread_quiet`, as for a type new to the
/// registry), and the apply takes the column alone from the ops it has
/// no other use for ([`take_quiet`]). Once: `adopt_row_shape` keeps the
/// new set in the collect that follows.
pub async fn reread_new_quiet(db: &Pool<Sqlite>, registry: &crate::Registry) -> CmdResult<()> {
    for table in registry.tables().iter().filter(|table| table.push) {
        let Some(quiet) = table.hooks.quiet else {
            continue;
        };
        let Some(kept) = settings::get(db, &shape_key(table.spec.entity)).await else {
            continue;
        };
        if kept != row_shape(table)
            && shape_parts(table, &kept).is_some_and(|(columns, _)| !columns.contains(&quiet))
        {
            crate::state::reread_quiet(db, registry, table.spec.entity).await?;
        }
    }
    Ok(())
}

/// While the logs are read again for a quiet column new to this build
/// ([`reread_new_quiet`]): what `op`, which the row `st` is not behind,
/// says of that column. The row as a whole is newer than the op and
/// keeps every other value; the column takes the value of the newest op
/// that carries it — an op of a sender that does not know the column
/// left it as it was on every device that does (`upsert` writes the
/// columns an op names), so the op at the head need not be the one.
/// `known`: the HLC of the op the column of each row is known from; an
/// older op read in a later cycle (a log that did not read at first)
/// brings nothing. A row that differs here from what was synced is left
/// alone: by the column — a word of this device, newer than any op read
/// again; by anything else — the next collect publishes it.
/// Whether the row was written.
async fn take_quiet(
    db: &Pool<Sqlite>,
    table: &Table,
    op: &Op,
    st: &RowSyncState,
    known: &mut BTreeMap<String, Hlc>,
) -> CmdResult<Option<bool>> {
    let Some(column) = table.hooks.quiet else {
        return Ok(None);
    };
    let Some(value @ (0 | 1)) = op.payload.get(column).and_then(Value::as_i64) else {
        return Ok(None);
    };
    if op.deleted || st.deleted || known.get(&st.id).is_some_and(|at| *at >= op.hlc) {
        return Ok(None);
    }
    let Some(row) = read_row(db, table, &st.id).await? else {
        return Ok(None);
    };
    if payload_hash(&row) != st.synced_hash {
        return Ok(None);
    }
    known.insert(st.id.clone(), op.hlc.clone());
    if row.get(column).and_then(Value::as_i64) == Some(value) {
        return Ok(Some(false));
    }
    update_row(db, table, &st.id, &[(column, Value::from(value))]).await?;
    let mut st = st.clone();
    st.synced_hash = payload_hash(&with_quiet(&row, column, value));
    save_row_state(db, &st).await?;
    Ok(Some(true))
}

/// The quiet column of `table` (`Hooks::quiet`) in `row`, when it holds 0
/// or 1: its name, and the other value.
fn quiet_other(table: &Table, row: &Value) -> Option<(&'static str, i64)> {
    let column = table.hooks.quiet?;
    match row.get(column)?.as_i64()? {
        value @ (0 | 1) => Some((column, 1 - value)),
        _ => None,
    }
}

/// `row` with its quiet column set to `value`.
fn with_quiet(row: &Value, column: &str, value: i64) -> Value {
    let mut other = row.clone();
    if let Some(object) = other.as_object_mut() {
        object.insert(column.into(), Value::from(value));
    }
    other
}

/// Whether `row` differs from what was synced (`synced_hash`) by its
/// quiet column alone: with the other value there, it hashes as synced.
fn quiet_only(table: &Table, row: &Value, synced_hash: &str) -> bool {
    quiet_other(table, row)
        .is_some_and(|(column, other)| payload_hash(&with_quiet(row, column, other)) == synced_hash)
}

/// The quiet column of the local row `id` when the row differs from what
/// was synced by it alone: its name and the value that was synced.
async fn quiet_pending(db: &Pool<Sqlite>, table: &Table, id: &str) -> CmdResult<Option<(&'static str, i64)>> {
    if table.hooks.quiet.is_none() {
        return Ok(None);
    }
    let Some(st) = load_row_state(db, table.spec.entity, id).await? else {
        return Ok(None);
    };
    let Some(row) = read_row(db, table, id).await? else {
        return Ok(None);
    };
    if st.deleted || !quiet_only(table, &row, &st.synced_hash) {
        return Ok(None);
    }
    Ok(quiet_other(table, &row))
}

// ── Push ─────────────────────────────────────────────────────────────────────

pub struct LocalChanges {
    pub ops: Vec<Op>,
    pub states: Vec<RowSyncState>,
}

fn make_op(table: &Table, id: &str, hlc: Hlc, payload: Value, deleted: bool) -> Op {
    Op {
        entity_type: table.spec.entity.into(),
        entity_id: id.into(),
        hlc,
        deleted,
        payload,
    }
}

/// What of a table differs from what was synced.
struct Unsynced {
    /// `(id, payload, hash, never synced)` of the rows changed or new.
    rows: Vec<(String, Value, String, bool)>,
    /// The ids among them of the rows that differ by their quiet column
    /// alone (`Hooks::quiet`).
    quiet: HashSet<String>,
    /// The states of the rows that disappeared since, when the table
    /// publishes deletes.
    gone: Vec<RowSyncState>,
}

async fn unsynced(db: &Pool<Sqlite>, table: &Table) -> CmdResult<Unsynced> {
    let mut states = load_row_states(db, table.spec.entity).await?;
    // The state of an id the table does not take, such as a setting key
    // no module registers any more, is not of a row that disappeared: its
    // tombstone would delete the value on every device (spec 9.2, rule 1).
    states.retain(|id, _| table.takes(id));
    let mut rows = Vec::new();
    let mut quiet = HashSet::new();
    for (id, payload) in read_rows(db, table).await? {
        let hash = payload_hash(&payload);
        let prev = states.remove(&id);
        if prev
            .as_ref()
            .is_some_and(|s| s.synced_hash == hash && !s.deleted)
        {
            continue;
        }
        if prev
            .as_ref()
            .is_some_and(|s| !s.deleted && quiet_only(table, &payload, &s.synced_hash))
        {
            quiet.insert(id.clone());
        }
        rows.push((id, payload, hash, prev.is_none()));
    }
    // Whatever is left in `states` has no row any more.
    let gone = if matches!(table.spec.delete, Delete::Ignore) {
        Vec::new()
    } else {
        states.into_values().filter(|s| !s.deleted).collect()
    };
    Ok(Unsynced { rows, quiet, gone })
}

/// Whether the next collect may publish rows of `table`: one differs from
/// what was synced, or disappeared. It writes nothing: a set of columns new
/// to the states (`adopt_row_shape`) counts as a change.
pub(crate) async fn unsent(db: &Pool<Sqlite>, table: &Table) -> CmdResult<bool> {
    let Unsynced { rows, gone, .. } = unsynced(db, table).await?;
    Ok(!rows.is_empty() || !gone.is_empty())
}

/// How many rows of `table` on this device no vault holds as they stand:
/// made here and never synced (all of them on a device that never synced),
/// or changed since the last sync. A row that differs by its quiet column
/// alone is no change of the person's, and a row deleted here is no data
/// left on the device: neither counts. It writes nothing.
pub(crate) async fn unsynced_count(db: &Pool<Sqlite>, table: &Table) -> CmdResult<usize> {
    let Unsynced { rows, quiet, .. } = unsynced(db, table).await?;
    Ok(rows.iter().filter(|(id, ..)| !quiet.contains(id)).count())
}

/// Rows of `tables` whose synced columns differ from what the vault has,
/// plus tombstones for rows that disappeared. Tables this build only
/// mirrors publish nothing. While the vault is read again for a new
/// registry, `reread` holds what the registries before it took: a row of a
/// type or setting key they did not take waits until the vault was read,
/// since the vault may hold a newer value of it (spec 9.2, rule 3). A row
/// that differs by its quiet column alone (`Hooks::quiet`) is left for
/// [`collect_quiet`]: it goes out once the cycle read the vault.
pub async fn collect_local_changes(
    core: &Core,
    clock: &mut HlcClock,
    tables: &[&Table],
    reread: Option<&[String]>,
) -> CmdResult<LocalChanges> {
    collect_rows(core, clock, tables, reread, None).await
}

/// The rows of `tables` that differ from what was synced by their quiet
/// column alone (`Hooks::quiet`), for the push a cycle makes after it
/// applied what it pulled: each is the row as the vault has it now, with
/// this device's word in that one column. Published by the collect before
/// the pull, the row of a device that fell behind would win over what
/// the others wrote since (the newest op wins, and a row goes whole).
///
/// `pulled`: the ops the cycle read. A row one of them is still to be
/// applied to — an op of that row newer than the one the row stands at:
/// it waits, its step failed — is not the vault's yet, and is left for
/// the cycle that applies it. What waits of other rows keeps nothing in:
/// an op that comes again every cycle would keep the word in for good.
pub async fn collect_quiet(
    core: &Core,
    clock: &mut HlcClock,
    tables: &[&Table],
    reread: Option<&[String]>,
    pulled: &[Op],
) -> CmdResult<LocalChanges> {
    collect_rows(core, clock, tables, reread, Some(pulled)).await
}

/// Whether an op among `pulled` is still to be applied to the row `id`
/// of `entity`: one newer than the op the row stands at.
async fn behind(db: &Pool<Sqlite>, entity: &str, id: &str, pulled: &[Op]) -> CmdResult<bool> {
    let of_row: Vec<&Hlc> = pulled
        .iter()
        .filter(|op| op.entity_type == entity && op.entity_id == id)
        .map(|op| &op.hlc)
        .collect();
    if of_row.is_empty() {
        return Ok(false);
    }
    let head = load_row_state(db, entity, id).await?.and_then(|state| state.head_hlc);
    Ok(of_row.into_iter().any(|hlc| head.as_ref().is_none_or(|head| head < hlc)))
}

/// [`collect_local_changes`], or with `pulled` [`collect_quiet`].
async fn collect_rows(
    core: &Core,
    clock: &mut HlcClock,
    tables: &[&Table],
    reread: Option<&[String]>,
    pulled: Option<&[Op]>,
) -> CmdResult<LocalChanges> {
    let db = &core.db;
    let quiet = pulled.is_some();
    let mut out = LocalChanges {
        ops: Vec::new(),
        states: Vec::new(),
    };

    for table in tables.iter().filter(|t| t.push) {
        let spec = &table.spec;
        let waits = |id: &str| reread.is_some_and(|known| !took(known, spec.entity, id));
        if quiet && table.hooks.quiet.is_none() {
            continue;
        }
        adopt_row_shape(db, table).await?;
        let Unsynced { rows, quiet: by_quiet, gone } = unsynced(db, table).await?;
        // The rows that disappeared go with the collect before the pull.
        let gone = if quiet { Vec::new() } else { gone };
        for (id, payload, hash, new) in rows {
            if waits(&id) || by_quiet.contains(&id) != quiet {
                continue;
            }
            if let Some(pulled) = pulled {
                if behind(db, spec.entity, &id, pulled).await? {
                    continue;
                }
            }
            if new {
                if let Some(publish_new) = table.hooks.publish_new {
                    if !publish_new(db, &payload).await {
                        continue;
                    }
                }
            }
            let hlc = clock.now();
            out.ops
                .push(make_op(table, &id, hlc.clone(), payload, false));
            out.states.push(RowSyncState {
                entity: spec.entity.into(),
                id,
                head_hlc: Some(hlc),
                synced_hash: hash,
                deleted: false,
            });
        }
        for mut st in gone.into_iter().filter(|s| !waits(&s.id)) {
            let hlc = clock.now();
            out.ops.push(make_op(
                table,
                &st.id,
                hlc.clone(),
                Value::Object(Map::new()),
                true,
            ));
            st.deleted = true;
            st.head_hlc = Some(hlc);
            out.states.push(st);
        }
    }
    Ok(out)
}

// ── Pull ─────────────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct ApplyOutcome {
    /// Entities with at least one applied op; the UI reloads their stores.
    pub changed: BTreeSet<String>,
    /// Setting keys with an applied op; their watchers are told.
    pub settings: BTreeSet<String>,
    /// Set when an op was skipped on a transient condition; peer heads must not advance.
    pub retry: Option<String>,
}

fn bind_json<'q>(
    q: Query<'q, Sqlite, SqliteArguments>,
    v: &Value,
) -> Query<'q, Sqlite, SqliteArguments> {
    match v {
        Value::Null => q.bind(None::<String>),
        Value::Bool(b) => q.bind(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => q.bind(i),
            None => q.bind(n.as_f64()),
        },
        Value::String(s) => q.bind(s.clone()),
        other => q.bind(other.to_string()),
    }
}

/// Run a statement built from code constants with JSON-typed bind values.
pub async fn exec(db: &Pool<Sqlite>, sql: String, values: &[Value]) -> CmdResult<u64> {
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for v in values {
        q = bind_json(q, v);
    }
    Ok(q.execute(db).await.map_err(AppError::db)?.rows_affected())
}

/// Columns the remote row carries and we sync; anything else keeps its local value.
fn known_columns(table: &Table, payload: &Map<String, Value>) -> Vec<(&'static str, Value)> {
    table
        .spec
        .columns
        .iter()
        .filter_map(|c| payload.get(*c).map(|v| (*c, v.clone())))
        .collect()
}

enum Upserted {
    Done {
        id: String,
        absorbed: Option<String>,
        /// The twin is newer than the op and kept its values.
        kept: bool,
    },
    Skip,
}

/// Whether the local row `twin`, which takes in an op of another id under
/// the same unique key, is newer than the op (LWW, audit A2-16): its last op
/// is not older, or it was edited here since it was last synced (the next
/// collect publishes it). A row with no state was never synced and takes
/// the op, as before.
async fn twin_is_newer(db: &Pool<Sqlite>, table: &Table, twin: &str, hlc: &Hlc) -> CmdResult<bool> {
    let Some(st) = load_row_state(db, table.spec.entity, twin).await? else {
        return Ok(false);
    };
    if st.head_hlc.as_ref().is_some_and(|head| head >= hlc) {
        return Ok(true);
    }
    Ok(!st.deleted && changed_here(db, table, &st).await?)
}

fn unique_vals<'a>(keys: &[&str], payload: &'a Map<String, Value>) -> Option<Vec<&'a str>> {
    keys.iter()
        .map(|k| payload.get(*k).and_then(Value::as_str))
        .collect()
}

async fn find_unique_other(
    db: &Pool<Sqlite>,
    table: &Table,
    keys: &[&str],
    vals: &[&str],
    id: &str,
) -> CmdResult<Option<String>> {
    let where_sql = keys
        .iter()
        .map(|k| format!("{k} = ?"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!(
        "SELECT {} FROM {} WHERE {} AND {} != ?",
        table.spec.pk, table.spec.table, where_sql, table.spec.pk
    );
    let mut q = sqlx::query_as::<_, (String,)>(AssertSqlSafe(sql));
    for v in vals {
        q = q.bind(*v);
    }
    q = q.bind(id);
    Ok(q.fetch_optional(db)
        .await
        .map_err(AppError::db)?
        .map(|(x,)| x))
}

/// Write the row. `Skip` when the table forbids inserts and the row is absent.
/// With the op's `hlc`, a twin takes the op's values only when the op is
/// newer ([`twin_is_newer`]); without one (a write that is not an op's), it
/// always does and the id that sorts first wins.
#[allow(clippy::too_many_arguments)]
async fn upsert(
    host: &Host<'_>,
    db: &Pool<Sqlite>,
    data_dir: &Path,
    table: &Table,
    id: &str,
    payload: &mut Map<String, Value>,
    aliases: &mut HashMap<String, String>,
    hlc: Option<&Hlc>,
    keep: Option<&'static str>,
) -> CmdResult<Upserted> {
    let spec = &table.spec;
    // Same unique key under another id: keep that row, absorb the remote id.
    let mut twin = None;
    let mut newer: Option<(String, bool)> = None;
    if let Some(keys) = spec.unique {
        if let Some(vals) = unique_vals(keys, payload) {
            if let Some(other_id) = find_unique_other(db, table, keys, &vals, id).await? {
                let remote_wins = match hlc {
                    Some(hlc) => {
                        let kept = twin_is_newer(db, table, &other_id, hlc).await?;
                        newer = Some((other_id.clone(), kept));
                        !kept
                    }
                    None => id < other_id.as_str(),
                };
                twin = Some(Twin {
                    id: other_id,
                    remote_wins,
                });
            }
        }
    }
    let mut cx = Upsert {
        host: *host,
        db,
        data_dir,
        id,
        payload,
        twin,
        aliases,
        keep_local: keep.into_iter().collect(),
        defaults: Vec::new(),
    };
    if let Some(before_upsert) = table.hooks.before_upsert {
        before_upsert(&mut cx).await?;
    }
    let Upsert {
        payload,
        twin,
        keep_local,
        defaults,
        ..
    } = cx;
    let cols: Vec<(&str, Value)> = known_columns(table, payload)
        .into_iter()
        .filter(|(c, _)| !keep_local.contains(c))
        .collect();

    if let (Some(twin), Some(keys)) = (twin, spec.unique) {
        // The twin a hook found was not compared yet.
        let kept = match (hlc, newer) {
            (Some(_), Some((checked, kept))) if checked == twin.id => kept,
            (Some(hlc), _) => twin_is_newer(db, table, &twin.id, hlc).await?,
            (None, _) => false,
        };
        if !kept {
            let skip: HashSet<&str> = keys.iter().copied().collect();
            let rest: Vec<(&str, Value)> = cols
                .into_iter()
                .filter(|(c, _)| !skip.contains(c))
                .collect();
            update_row(db, table, &twin.id, &rest).await?;
        }
        return Ok(Upserted::Done {
            id: twin.id,
            absorbed: Some(id.into()),
            kept,
        });
    }

    if !spec.insert {
        return if update_row(db, table, id, &cols).await? {
            Ok(Upserted::Done {
                id: id.into(),
                absorbed: None,
                kept: false,
            })
        } else {
            Ok(Upserted::Skip)
        };
    }

    let mut names = vec![spec.pk.to_string()];
    let mut values = vec![Value::String(id.into())];
    for (c, v) in cols.iter().chain(defaults.iter()) {
        names.push((*c).into());
        values.push(v.clone());
    }
    let placeholders = vec!["?"; names.len()].join(", ");
    let set: Vec<String> = cols
        .iter()
        .map(|(c, _)| format!("{c} = excluded.{c}"))
        .collect();
    let on_conflict = if set.is_empty() {
        "DO NOTHING".to_string()
    } else {
        format!("DO UPDATE SET {}", set.join(", "))
    };
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT({}) {}",
        spec.table,
        names.join(", "),
        placeholders,
        spec.pk,
        on_conflict
    );
    exec(db, sql, &values).await?;
    Ok(Upserted::Done {
        id: id.into(),
        absorbed: None,
        kept: false,
    })
}

async fn update_row(
    db: &Pool<Sqlite>,
    table: &Table,
    id: &str,
    cols: &[(&str, Value)],
) -> CmdResult<bool> {
    let spec = &table.spec;
    if cols.is_empty() {
        let sql = format!("SELECT 1 FROM {} WHERE {} = ?", spec.table, spec.pk);
        let exists: Option<(i64,)> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(db)
            .await
            .map_err(AppError::db)?;
        return Ok(exists.is_some());
    }
    let set: Vec<String> = cols.iter().map(|(c, _)| format!("{c} = ?")).collect();
    let sql = format!(
        "UPDATE {} SET {} WHERE {} = ?",
        spec.table,
        set.join(", "),
        spec.pk
    );
    let mut values: Vec<Value> = cols.iter().map(|(_, v)| v.clone()).collect();
    values.push(Value::String(id.into()));
    Ok(exec(db, sql, &values).await? > 0)
}

pub fn is_fk_error(e: &AppError) -> bool {
    let s = e.to_string();
    s.contains("787") || s.contains("FOREIGN KEY")
}

async fn row_exists(db: &Pool<Sqlite>, table: &str, id: &str) -> CmdResult<bool> {
    let sql = format!("SELECT 1 FROM {table} WHERE id = ? LIMIT 1");
    let row: Option<(i64,)> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(AppError::db)?;
    Ok(row.is_some())
}

async fn drop_missing_ref(
    db: &Pool<Sqlite>,
    payload: &mut Map<String, Value>,
    key: &str,
    table: &str,
) -> CmdResult<()> {
    let Some(id) = payload
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    if !row_exists(db, table, id).await? {
        payload.insert(key.into(), Value::Null);
    }
    Ok(())
}

/// Clear or wait for references whose row is not on this device yet.
async fn sanitize_payload(
    db: &Pool<Sqlite>,
    table: &Table,
    payload: &mut Map<String, Value>,
) -> CmdResult<bool> {
    let spec = &table.spec;
    for required in spec.requires {
        let Some(id) = payload
            .get(required.key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        if !row_exists(db, required.table, id).await? {
            return Ok(false);
        }
    }
    for r in spec.refs {
        drop_missing_ref(db, payload, r.key, r.table).await?;
    }
    match table.hooks.sanitize {
        Some(sanitize) => sanitize(db, payload).await,
        None => Ok(true),
    }
}

/// Puts before deletes; puts in the order of `tables`, a row that names a
/// parent of its own table after one that does not; deletes in reverse.
fn apply_order(tables: &[&Table], op: &Op) -> (u8, usize, u8, Hlc) {
    let idx = tables
        .iter()
        .position(|t| t.spec.entity == op.entity_type)
        .unwrap_or(usize::MAX);
    let n = tables.len();
    if op.deleted {
        (
            1,
            n.saturating_sub(idx.saturating_add(1)),
            0,
            op.hlc.clone(),
        )
    } else {
        let names_parent = tables.get(idx).is_some_and(|t| {
            t.spec.refs.iter().any(|r| {
                r.table == t.spec.table
                    && matches!(op.payload.get(r.key), Some(Value::String(s)) if !s.is_empty())
            })
        });
        (0, idx, u8::from(names_parent), op.hlc.clone())
    }
}

async fn apply_links(
    db: &Pool<Sqlite>,
    table: &Table,
    id: &str,
    payload: &Map<String, Value>,
) -> CmdResult<()> {
    for link in table.spec.links {
        let Some(ids) = payload.get(link.key).and_then(Value::as_array) else {
            continue;
        };
        let del = format!("DELETE FROM {} WHERE {} = ?", link.table, link.parent_col);
        exec(db, del, &[Value::String(id.into())]).await?;
        let ins = format!(
            "INSERT OR IGNORE INTO {} ({}, {}) VALUES (?, ?)",
            link.table, link.parent_col, link.child_col
        );
        for child in ids.iter().filter_map(Value::as_str).filter(|c| valid_id(c)) {
            if let Some(child_table) = link.child_table {
                if !row_exists(db, child_table, child).await? {
                    continue;
                }
            }
            exec(
                db,
                ins.clone(),
                &[Value::String(id.into()), Value::String(child.into())],
            )
            .await?;
        }
    }
    Ok(())
}

/// Delete a row the vault deleted, through the table's hook when it has one.
pub(crate) async fn delete_row(
    host: &Host<'_>,
    core: &Core,
    table: &Table,
    id: &str,
) -> CmdResult<Deletion> {
    let decision = match table.hooks.on_delete {
        Some(on_delete) => on_delete(host, core, id).await?,
        None => Deletion::Plain,
    };
    if let (Deletion::Plain, Delete::Plain(extra)) = (&decision, &table.spec.delete) {
        delete_plain(&core.db, table, extra, id).await?;
    }
    if let (Some(after_write), Deletion::Plain | Deletion::Done) = (table.hooks.after_write, &decision) {
        after_write(host).await;
    }
    Ok(decision)
}

/// The spec's own statements, the link rows, then the row itself.
pub async fn delete_plain(
    db: &Pool<Sqlite>,
    table: &Table,
    extra: &[&str],
    id: &str,
) -> CmdResult<()> {
    let spec = &table.spec;
    let id_arg = [Value::String(id.into())];
    for sql in extra.iter() {
        exec(db, sql.to_string(), &id_arg).await?;
    }
    for link in spec.links {
        exec(
            db,
            format!("DELETE FROM {} WHERE {} = ?", link.table, link.parent_col),
            &id_arg,
        )
        .await?;
    }
    exec(
        db,
        format!("DELETE FROM {} WHERE {} = ?", spec.table, spec.pk),
        &id_arg,
    )
    .await?;
    Ok(())
}

/// What became of a remote row.
pub enum Put {
    /// Skipped on a transient condition; the op must be delivered again.
    Retry(String),
    /// The table takes no new rows and has none under this id.
    Skip,
    Done {
        /// The row that holds the values now.
        id: String,
        /// The op's id, when a local row with the same unique key took it in.
        absorbed: Option<String>,
        /// Hash of what the table now holds, so the next collect sees no change.
        synced_hash: String,
        /// The local row that took the op's id in is newer than the op and
        /// kept its values (LWW); its state stays as it is.
        kept: bool,
    },
}

/// Write one remote row: references to rows that are not here are cleared or
/// waited for, the row is upserted, its link rows replaced. Works on the
/// database and the data directory, without the running app; the hook
/// `before_upsert` reaches the states it needs through `host`.
pub async fn put_row(
    host: &Host<'_>,
    db: &Pool<Sqlite>,
    data_dir: &Path,
    table: &Table,
    id: &str,
    payload: Map<String, Value>,
    aliases: &mut HashMap<String, String>,
) -> CmdResult<Put> {
    put_row_at(host, db, data_dir, table, id, payload, aliases, None).await
}

/// [`put_row`] of an op stamped `hlc`: a local twin newer than it keeps
/// its values ([`twin_is_newer`]).
#[allow(clippy::too_many_arguments)]
async fn put_row_at(
    host: &Host<'_>,
    db: &Pool<Sqlite>,
    data_dir: &Path,
    table: &Table,
    id: &str,
    mut payload: Map<String, Value>,
    aliases: &mut HashMap<String, String>,
    hlc: Option<&Hlc>,
) -> CmdResult<Put> {
    let entity = table.spec.entity;
    if !sanitize_payload(db, table, &mut payload).await? {
        return Ok(Put::Retry(format!("{entity} {id} waiting for parent")));
    }
    // What this device said of the row on its own word since the last
    // sync stays (`Hooks::quiet`): the op brings every other column.
    let quiet = quiet_pending(db, table, id).await?;
    let keep = quiet.map(|(column, _)| column);
    let applied = match upsert(host, db, data_dir, table, id, &mut payload, aliases, hlc, keep).await {
        Ok(v) => v,
        Err(e) if is_fk_error(&e) => {
            return Ok(Put::Retry(format!("{entity} {id}: {e}")));
        }
        Err(e) => return Err(e),
    };
    match applied {
        Upserted::Skip => Ok(Put::Skip),
        Upserted::Done { id, absorbed, kept } => {
            if !kept {
                apply_links(db, table, &id, &payload).await?;
            }
            let synced_hash = match read_row(db, table, &id).await? {
                // The quiet column kept its local value: what was synced
                // is the row with the value the op names — or, from a
                // sender that does not know the column, the one synced
                // before —, so the row still differs by that column
                // alone and goes out after the apply (`collect_quiet`).
                Some(local) => match quiet.filter(|_| !kept && absorbed.is_none()) {
                    Some((column, synced)) => {
                        let theirs = payload.get(column).and_then(Value::as_i64).unwrap_or(synced);
                        payload_hash(&with_quiet(&local, column, theirs))
                    }
                    None => payload_hash(&local),
                },
                None => payload_hash(&Value::Object(payload)),
            };
            // After the hash of the row as it came: what the hook writes
            // into the row is this device's, and the next collect publishes it.
            if let Some(after_write) = table.hooks.after_write {
                after_write(host).await;
            }
            Ok(Put::Done {
                id,
                absorbed,
                synced_hash,
                kept,
            })
        }
    }
}

/// The newest op of each row that was not here when the op came, for a
/// table that takes no inserts (`TableSpec::hold`): a row another device
/// brings back later. A pull brings an op once, so it is kept in a setting
/// that is not synced, and applied when the row appears.
struct Held<'t> {
    table: &'t Table,
    key: &'static str,
    by_id: BTreeMap<String, HeldOp>,
    changed: bool,
}

#[derive(Serialize, Deserialize)]
struct HeldOp {
    hlc: String,
    payload: Value,
}

impl<'t> Held<'t> {
    /// What is kept. A value that cannot be read counts as nothing kept.
    async fn load(db: &Pool<Sqlite>, table: &'t Table, key: &'static str) -> Self {
        let by_id = settings::get(db, key)
            .await
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        Self {
            table,
            key,
            by_id,
            changed: false,
        }
    }

    /// Take out the ops of the rows that are here now.
    async fn take_present(&mut self, db: &Pool<Sqlite>) -> CmdResult<Vec<Op>> {
        if self.by_id.is_empty() {
            return Ok(Vec::new());
        }
        let spec = &self.table.spec;
        let ids: Vec<&String> = self.by_id.keys().collect();
        let sql = format!(
            "SELECT {pk} FROM {table} WHERE {pk} IN (SELECT value FROM json_each(?))",
            pk = spec.pk,
            table = spec.table
        );
        let present: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(serde_json::to_string(&ids).map_err(AppError::other)?)
            .fetch_all(db)
            .await
            .map_err(AppError::db)?;
        let mut ops = Vec::new();
        for id in present {
            let Some(held) = self.by_id.remove(&id) else {
                continue;
            };
            self.changed = true;
            if let Some(hlc) = Hlc::decode(&held.hlc) {
                ops.push(Op {
                    entity_type: spec.entity.into(),
                    entity_id: id,
                    hlc,
                    deleted: false,
                    payload: held.payload,
                });
            }
        }
        Ok(ops)
    }

    /// Keep `op` unless a newer one is kept for its row.
    fn hold(&mut self, op: &Op) {
        let newer_kept = self
            .by_id
            .get(&op.entity_id)
            .and_then(|held| Hlc::decode(&held.hlc))
            .is_some_and(|hlc| hlc >= op.hlc);
        if newer_kept {
            return;
        }
        self.by_id.insert(
            op.entity_id.clone(),
            HeldOp {
                hlc: op.hlc.encode(),
                payload: op.payload.clone(),
            },
        );
        self.changed = true;
    }

    async fn save(&self, db: &Pool<Sqlite>) -> CmdResult<()> {
        if !self.changed {
            return Ok(());
        }
        if self.by_id.is_empty() {
            return settings::delete(db, self.key).await;
        }
        let json = serde_json::to_string(&self.by_id).map_err(AppError::other)?;
        settings::set(db, self.key, &json).await
    }
}

/// The rows `ops` would write that were edited here since they were last
/// pushed or applied: the edits made after the collect of the cycle.
#[derive(Default)]
pub struct Edited(HashSet<(String, String)>);

impl Edited {
    fn has(&self, entity: &str, id: &str) -> bool {
        self.0.contains(&(entity.to_string(), id.to_string()))
    }
}

/// Find the [`Edited`] rows among those of `tables` that `ops` would write.
/// Read before any op of the pull is written, so that what an op does to
/// another row (a deleted folder clears the parent of its children, a
/// handler writes a column) is not taken for an edit. Only the tables that
/// publish count: a mirrored row is never published from here.
pub async fn edited_rows(db: &Pool<Sqlite>, tables: &[&Table], ops: &[Op]) -> CmdResult<Edited> {
    let mut checked = HashSet::new();
    let mut edited = HashSet::new();
    for op in ops {
        let Some(table) = tables
            .iter()
            .find(|t| t.spec.entity == op.entity_type && t.push)
        else {
            continue;
        };
        let key = (op.entity_type.clone(), op.entity_id.clone());
        if checked.contains(&key) || !table.takes(&op.entity_id) || !valid_id(&op.entity_id) {
            continue;
        }
        let Some(st) = load_row_state(db, table.spec.entity, &op.entity_id).await? else {
            checked.insert(key);
            continue;
        };
        // An op the row is newer than writes nothing; a later op of the
        // same row may.
        if st.head_hlc.as_ref().is_some_and(|h| *h >= op.hlc) {
            continue;
        }
        if !st.deleted && changed_here(db, table, &st).await? {
            edited.insert(key.clone());
        }
        checked.insert(key);
    }
    Ok(Edited(edited))
}

/// Apply remote row ops of `tables` (LWW by HLC). Parents first so FK checks
/// pass. Hooks reach the states of the modules through `host`. A row edited
/// here since the last push or apply keeps its value ([`edited_rows`]).
pub async fn apply_ops(
    host: &Host<'_>,
    core: &Core,
    tables: &[&Table],
    ops: &[Op],
) -> CmdResult<ApplyOutcome> {
    let edited = edited_rows(&core.db, tables, ops).await?;
    apply_ops_except(host, core, tables, ops, &edited).await
}

/// [`apply_ops`] with the edited rows found before: a cycle finds them once,
/// before the first of its apply steps writes anything.
pub async fn apply_ops_except(
    host: &Host<'_>,
    core: &Core,
    tables: &[&Table],
    ops: &[Op],
    edited: &Edited,
) -> CmdResult<ApplyOutcome> {
    let db = &core.db;
    let mut outcome = ApplyOutcome::default();
    let mut held = Vec::new();
    for table in tables {
        if let Some(key) = table.spec.hold {
            held.push(Held::load(db, table, key).await);
        }
    }
    let mut returned = Vec::new();
    for h in &mut held {
        returned.extend(h.take_present(db).await?);
    }

    let table_of = |entity: &str| tables.iter().find(|t| t.spec.entity == entity).copied();
    // Ops of a type or a setting key this build does not register leave no
    // state behind (spec 9.2, rule 1).
    let mut pending: Vec<&Op> = ops
        .iter()
        .chain(&returned)
        .filter(|op| {
            table_of(&op.entity_type).is_some_and(|t| t.takes(&op.entity_id))
                && valid_id(&op.entity_id)
        })
        .collect();
    pending.sort_by_key(|op| apply_order(tables, op));

    let mut aliases: HashMap<String, String> = HashMap::new();
    let mut twins: BTreeMap<String, String> =
        settings::get_json(db, TWINS_KEY).await.unwrap_or_default();
    // Set while the logs are read again for a quiet column (`take_quiet`).
    let mut quiet = crate::state::quiet_reread(db).await;
    for op in pending {
        let table = table_of(&op.entity_type).expect("filtered");
        let spec = &table.spec;
        let id = op.entity_id.as_str();
        let prev = load_row_state(db, spec.entity, id).await?;
        if prev
            .as_ref()
            .and_then(|s| s.head_hlc.as_ref())
            .map(|h| *h >= op.hlc)
            .unwrap_or(false)
        {
            // Nothing of the row — but, read again for it, its quiet column.
            if let (Some(known), Some(st)) = (quiet.as_mut(), prev.as_ref()) {
                if let Some(of_type) = known.get_mut(spec.entity) {
                    if let Some(written) = take_quiet(db, table, op, st, of_type).await? {
                        crate::state::set_quiet_reread(db, known).await?;
                        if written {
                            after_row(core, table, id).await?;
                            changed(&mut outcome, table, id);
                        }
                    }
                }
            }
            continue;
        }
        // A row edited here since it was last pushed or applied keeps its
        // value: the next collect publishes it with a newer HLC, which wins
        // on every device (LWW). Written over, the edit would be lost
        // without an op. A tombstone waits the same way.
        if edited.has(spec.entity, id) {
            continue;
        }
        let mut st = RowSyncState {
            entity: spec.entity.into(),
            id: id.into(),
            head_hlc: Some(op.hlc.clone()),
            ..Default::default()
        };

        if op.deleted {
            if matches!(spec.delete, Delete::Ignore) {
                continue;
            }
            // The tombstone of an id a local row took in under its unique
            // key is that row's (audit A2-16).
            let alias = twin_key(spec.entity, id);
            if let Some(twin) = twins.get(&alias).cloned() {
                if read_row(db, table, id).await?.is_none() {
                    match delete_twin(host, core, table, &twin, &op.hlc).await? {
                        TwinTombstone::Retry(reason) => {
                            outcome.retry = Some(reason);
                            continue;
                        }
                        TwinTombstone::Kept => {}
                        TwinTombstone::Deleted => changed(&mut outcome, table, &twin),
                    }
                    st.deleted = true;
                    save_row_state(db, &st).await?;
                    twins.remove(&alias);
                    save_twins(db, &twins).await?;
                    continue;
                }
                twins.remove(&alias);
                save_twins(db, &twins).await?;
            }
            match delete_row(host, core, table, id).await {
                Ok(Deletion::Later) => {
                    outcome.retry = Some(format!("{} {id} is in use", spec.entity));
                    continue;
                }
                // The row stays; an empty hash makes the next cycle publish it again.
                Ok(Deletion::Keep) => {
                    after_row(core, table, id).await?;
                    st.synced_hash = String::new();
                    save_row_state(db, &st).await?;
                    continue;
                }
                Ok(Deletion::Plain | Deletion::Done) => after_row(core, table, id).await?,
                Err(e) if is_fk_error(&e) => {
                    outcome.retry = Some(format!("{} {id}: {e}", spec.entity));
                    continue;
                }
                Err(e) => return Err(e),
            }
            st.deleted = true;
            save_row_state(db, &st).await?;
            changed(&mut outcome, table, id);
            continue;
        }

        let payload = op.payload.as_object().cloned().unwrap_or_default();
        match put_row_at(
            host,
            db,
            &core.app_data_dir,
            table,
            id,
            payload,
            &mut aliases,
            Some(&op.hlc),
        )
        .await?
        {
            Put::Retry(reason) => {
                outcome.retry = Some(reason);
                continue;
            }
            Put::Skip => {
                if let Some(h) = held.iter_mut().find(|h| h.table.spec.entity == spec.entity) {
                    h.hold(op);
                }
                continue;
            }
            Put::Done {
                id: applied_id,
                absorbed,
                synced_hash,
                kept,
            } => {
                after_row(core, table, &applied_id).await?;
                if let Some(old) = &absorbed {
                    after_row(core, table, old).await?;
                }
                // A twin newer than the op keeps its values and its state.
                if !kept {
                    st.id = applied_id.clone();
                    st.synced_hash = synced_hash;
                    save_row_state(db, &st).await?;
                    // The quiet column is known from this op on: an older
                    // one, read again later, says nothing of it.
                    if let Some(known) = quiet.as_mut() {
                        let names = table.hooks.quiet.is_some_and(|column| op.payload.get(column).is_some());
                        if let Some(of_type) = known.get_mut(spec.entity).filter(|_| names) {
                            of_type.insert(applied_id.clone(), op.hlc.clone());
                            crate::state::set_quiet_reread(db, known).await?;
                        }
                    }
                }
                // Recorded before the state of the alias, op by op: an apply
                // that stops halfway leaves no alias whose twin is unknown.
                match &absorbed {
                    Some(old) => {
                        twins.insert(twin_key(spec.entity, old), applied_id);
                        save_twins(db, &twins).await?;
                    }
                    None => {
                        if twins.remove(&twin_key(spec.entity, &applied_id)).is_some() {
                            save_twins(db, &twins).await?;
                        }
                    }
                }
                if let Some(old) = absorbed {
                    save_row_state(
                        db,
                        &RowSyncState {
                            entity: spec.entity.into(),
                            id: old,
                            head_hlc: Some(op.hlc.clone()),
                            deleted: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                }
                changed(&mut outcome, table, id);
                outcome
                    .changed
                    .extend(spec.also_changes.iter().map(|e| e.to_string()));
            }
        }
    }
    for h in &held {
        h.save(db).await?;
    }
    Ok(outcome)
}

/// Write what [`TWINS_KEY`] holds.
async fn save_twins(db: &Pool<Sqlite>, twins: &BTreeMap<String, String>) -> CmdResult<()> {
    if twins.is_empty() {
        settings::delete(db, TWINS_KEY).await
    } else {
        settings::set_json(db, TWINS_KEY, twins).await
    }
}

/// The ids a local row took in under its unique key ([`Twin`]): `<entity>/<id>`
/// of the op's id → the id of the row. A tombstone of such an id deletes
/// that row (audit A2-16). Device-local, cleared with the binding.
pub const TWINS_KEY: &str = "sync_twins";

fn twin_key(entity: &str, id: &str) -> String {
    format!("{entity}/{id}")
}

/// What a tombstone of an id `twin` took in did to `twin`.
enum TwinTombstone {
    /// Not now (the row is in use, a reference fails): the op comes again.
    Retry(String),
    /// The twin stays: it is newer, already gone, or its hook keeps it
    /// (then the next collect publishes it again).
    Kept,
    /// The twin is deleted. Its state stays without `deleted` and with the
    /// tombstone's HLC, so the next collect publishes its own tombstone for
    /// the devices that know it by its id.
    Deleted,
}

/// The tombstone of an id `twin` took in, stamped `hlc`, applied to `twin`
/// as if it were its own: LWW against its state, through the table's hook.
async fn delete_twin(
    host: &Host<'_>,
    core: &Core,
    table: &Table,
    twin: &str,
    hlc: &Hlc,
) -> CmdResult<TwinTombstone> {
    let db = &core.db;
    let entity = table.spec.entity;
    let Some(mut st) = load_row_state(db, entity, twin).await? else {
        return Ok(TwinTombstone::Kept);
    };
    if st.deleted
        || read_row(db, table, twin).await?.is_none()
        || twin_is_newer(db, table, twin, hlc).await?
    {
        return Ok(TwinTombstone::Kept);
    }
    match delete_row(host, core, table, twin).await {
        Ok(Deletion::Later) => Ok(TwinTombstone::Retry(format!("{entity} {twin} is in use"))),
        Ok(Deletion::Keep) => {
            after_row(core, table, twin).await?;
            st.synced_hash = String::new();
            save_row_state(db, &st).await?;
            Ok(TwinTombstone::Kept)
        }
        Ok(Deletion::Plain | Deletion::Done) => {
            after_row(core, table, twin).await?;
            st.head_hlc = Some(hlc.clone());
            save_row_state(db, &st).await?;
            Ok(TwinTombstone::Deleted)
        }
        Err(e) if is_fk_error(&e) => Ok(TwinTombstone::Retry(format!("{entity} {twin}: {e}"))),
        Err(e) => Err(e),
    }
}

/// Whether the next collect would publish the row of `st`: its synced columns
/// differ from what was last pushed or applied (an empty hash, left by a
/// kept tombstone, always does), or it is gone and the table publishes
/// tombstones.
async fn changed_here(db: &Pool<Sqlite>, table: &Table, st: &RowSyncState) -> CmdResult<bool> {
    Ok(match read_row(db, table, &st.id).await? {
        // A row that differs by its quiet column alone is not edited
        // here: the op is applied over it (`Hooks::quiet`).
        Some(row) => payload_hash(&row) != st.synced_hash && !quiet_only(table, &row, &st.synced_hash),
        None => !matches!(table.spec.delete, Delete::Ignore),
    })
}

/// The hook `after_row` of the table, if it has one.
async fn after_row(core: &Core, table: &Table, id: &str) -> CmdResult<()> {
    match table.hooks.after_row {
        Some(after_row) => after_row(core, id).await,
        None => Ok(()),
    }
}

fn changed(outcome: &mut ApplyOutcome, table: &Table, id: &str) {
    outcome.changed.insert(table.spec.entity.into());
    if table.spec.entity == crate::system::SETTING_ENTITY {
        outcome.settings.insert(id.into());
    }
}

/// Once the cycle applied the rows of one stream: the watchers of changed
/// settings, the hooks of changed entities, then the UI hears which stores to
/// reload.
pub async fn finish_apply(host: &Host<'_>, core: &Core, tables: &[&Table], outcome: &ApplyOutcome) {
    for key in &outcome.settings {
        core.settings.changed(key).await;
    }
    for table in tables {
        if let Some(after_apply) = table.hooks.after_apply {
            if outcome.changed.contains(table.spec.entity) {
                after_apply(host).await;
            }
        }
    }
    if !outcome.changed.is_empty() {
        host.emit(
            EVENT_CHANGED,
            outcome.changed.iter().cloned().collect::<Vec<_>>(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Hooks, Plan, Registry, Step, TableSpec};
    use serde_json::json;
    use std::any::{Any, TypeId};
    use veydan_core::{db, BoxFuture, Directory, Schema};

    const THINGS: Schema = Schema {
        module: "things",
        steps: &[
            "CREATE TABLE things (
            id   TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            flag INTEGER NOT NULL DEFAULT 0
        )",
            "CREATE TABLE tags (
            id    TEXT PRIMARY KEY NOT NULL,
            name  TEXT NOT NULL UNIQUE,
            color TEXT NOT NULL DEFAULT ''
        )",
        ],
    };
    const ROWS: &[&str] = &[
        "password_vault",
        "setting",
        "label",
        "thing",
        "thing_flag",
        "tag",
    ];
    const PLAN: Plan = Plan {
        collect: &[Step::rows("rows", None, "app", ROWS)],
        apply: &[Step::rows("rows", None, "app", ROWS)],
        late: &[],
    };

    /// A thing survives a tombstone while its name says so.
    fn keep_the_kept<'a>(
        _host: &'a Host<'a>,
        core: &'a Core,
        id: &'a str,
    ) -> BoxFuture<'a, CmdResult<Deletion>> {
        Box::pin(async move {
            let name: String = sqlx::query_scalar("SELECT name FROM things WHERE id = ?")
                .bind(id)
                .fetch_one(&core.db)
                .await
                .map_err(AppError::db)?;
            Ok(if name == "kept" {
                Deletion::Keep
            } else {
                Deletion::Plain
            })
        })
    }

    /// What the owner of things heard of the rows sync wrote or removed, in
    /// a setting: the ids, with whether the row is there.
    fn heard<'a>(core: &'a Core, id: &'a str) -> BoxFuture<'a, CmdResult<()>> {
        Box::pin(async move {
            let here: Option<i64> = sqlx::query_scalar("SELECT 1 FROM things WHERE id = ?")
                .bind(id)
                .fetch_optional(&core.db)
                .await
                .map_err(AppError::db)?;
            let line = format!("{id}:{}", if here.is_some() { "here" } else { "gone" });
            let mut seen = settings::get(&core.db, "heard").await.unwrap_or_default();
            seen.push_str(&line);
            seen.push(' ');
            settings::set(&core.db, "heard", &seen).await
        })
    }

    fn things(registry: &mut Registry) {
        registry.setting("thing_key");
        registry.table(
            TableSpec::plain("thing", "things", &["name"]),
            Hooks {
                on_delete: Some(keep_the_kept),
                after_row: Some(heard),
                ..Hooks::default()
            },
        );
        registry.table(
            TableSpec {
                insert: false,
                delete: Delete::Ignore,
                hold: Some("held_flags"),
                ..TableSpec::plain("thing_flag", "things", &["flag"])
            },
            Hooks::default(),
        );
        // A tag is its name: one of another id with the same name is a twin.
        registry.table(
            TableSpec {
                unique: Some(&["name"]),
                ..TableSpec::plain("tag", "tags", &["name", "color"])
            },
            Hooks::default(),
        );
    }

    struct NoStates;

    impl crate::States for NoStates {
        fn state(&self, _: TypeId) -> Option<&(dyn Any + Send + Sync)> {
            None
        }
    }

    async fn setup() -> (Core, Registry, tempfile::TempDir) {
        setup_with(&[veydan_core::SCHEMA, crate::SCHEMA, THINGS]).await
    }

    async fn setup_with(schemas: &[Schema]) -> (Core, Registry, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(&dir.path().join(db::DB_FILE), schemas)
            .await
            .unwrap();
        let mut registry = Registry::new();
        registry.add("things", things);
        let registry = registry.finish(&PLAN).unwrap();
        (
            Core::new(pool, dir.path().to_owned(), Directory::default()),
            registry,
            dir,
        )
    }

    fn op(entity: &str, id: &str, wall_ms: u64, payload: Option<Value>) -> Op {
        Op {
            entity_type: entity.into(),
            entity_id: id.into(),
            hlc: Hlc {
                wall_ms,
                counter: 0,
                device_id: "peer".into(),
            },
            deleted: payload.is_none(),
            payload: payload.unwrap_or_else(|| json!({})),
        }
    }

    async fn apply(core: &Core, registry: &Registry, ops: &[Op]) -> ApplyOutcome {
        let host = Host::States(&NoStates);
        apply_ops(&host, core, &registry.rows(ROWS), ops)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_op_for_a_row_that_is_not_here_waits_for_the_row() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        let flag = op("thing_flag", "t-1", 1000, Some(json!({ "flag": 1 })));
        let outcome = apply(&core, &registry, std::slice::from_ref(&flag)).await;
        assert!(outcome.changed.is_empty());
        assert!(load_row_state(db, "thing_flag", "t-1")
            .await
            .unwrap()
            .is_none());
        assert!(settings::get(db, "held_flags").await.is_some());

        sqlx::query("INSERT INTO things (id, name) VALUES ('t-1', 'back')")
            .execute(db)
            .await
            .unwrap();
        let outcome = apply(&core, &registry, &[]).await;
        assert!(outcome.changed.contains("thing_flag"));
        let stored: i64 = sqlx::query_scalar("SELECT flag FROM things WHERE id = 't-1'")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(stored, 1);
        assert_eq!(settings::get(db, "held_flags").await, None);
        let st = load_row_state(db, "thing_flag", "t-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(st.head_hlc, Some(flag.hlc));
    }

    /// An id of dots alone reaches neither a row nor a hook: a hook that
    /// joins `..` to a folder names the folder above it. The colon of the
    /// ids of `label` stays.
    #[tokio::test]
    async fn an_id_of_dots_alone_is_not_applied() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        let ops = [
            op("thing", "..", 1000, Some(json!({ "name": "up" }))),
            op("thing", ".", 1001, Some(json!({ "name": "here" }))),
            op("thing", "...", 1002, Some(json!({ "name": "dots" }))),
            op("thing", "..", 1003, None),
        ];
        let outcome = apply(&core, &registry, &ops).await;
        assert!(outcome.changed.is_empty());
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM things")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        for id in ["..", ".", "..."] {
            assert!(load_row_state(db, "thing", id).await.unwrap().is_none());
        }
        assert_eq!(settings::get(db, "heard").await, None);

        assert!(["", ".", "..", "..."].iter().all(|id| !valid_id(id)));
        assert!(["a.b", "..a", "tag:t-1", "default"]
            .iter()
            .all(|id| valid_id(id)));
    }

    /// Spec 9.2, rule 1: an op of a type or a setting key no module
    /// registered leaves neither a row nor a state; a tombstone would follow.
    #[cfg(desktop)]
    #[tokio::test]
    async fn what_nobody_registered_leaves_no_trace() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        let ops = [
            op("setting", "thing_key", 1000, Some(json!({ "value": "1" }))),
            op("setting", "other_key", 1000, Some(json!({ "value": "1" }))),
            op("stranger", "s-1", 1000, Some(json!({ "name": "x" }))),
        ];
        let outcome = apply(&core, &registry, &ops).await;

        assert_eq!(
            outcome.settings.into_iter().collect::<Vec<_>>(),
            ["thing_key"]
        );
        assert_eq!(settings::get(db, "thing_key").await.as_deref(), Some("1"));
        assert_eq!(settings::get(db, "other_key").await, None);
        for (entity, id) in [("setting", "other_key"), ("stranger", "s-1")] {
            assert!(load_row_state(db, entity, id).await.unwrap().is_none());
        }
        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(
            &core,
            &mut clock,
            &registry.rows(&["setting", "thing"]),
            None,
        )
        .await
        .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
    }

    /// Spec 9.2, rule 1, on the side of the push: a setting key the registry
    /// took once and no longer registers keeps its value here and is not
    /// deleted on every other device.
    #[cfg(desktop)]
    #[tokio::test]
    async fn a_key_no_longer_registered_is_not_deleted_everywhere() {
        let (core, registry, _dir) = setup().await;
        apply(
            &core,
            &registry,
            &[op(
                "setting",
                "thing_key",
                1000,
                Some(json!({ "value": "1" })),
            )],
        )
        .await;
        let mut narrower = Registry::new();
        narrower.add("things", |registry| {
            registry.table(
                TableSpec::plain("thing", "things", &["name"]),
                Hooks::default(),
            )
        });
        const NARROWER: Plan = Plan {
            collect: &[Step::rows("rows", None, "app", ROWS)],
            apply: &[Step::rows("rows", None, "app", ROWS)],
            late: &[],
        };
        let narrower = narrower.finish(&NARROWER).unwrap();

        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &narrower.rows(&["setting"]), None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
        assert_eq!(
            settings::get(&core.db, "thing_key").await.as_deref(),
            Some("1")
        );
    }

    #[tokio::test]
    async fn a_row_its_hook_keeps_is_published_again() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        let puts = [
            op("thing", "t-1", 1000, Some(json!({ "name": "kept" }))),
            op("thing", "t-2", 1000, Some(json!({ "name": "gone" }))),
        ];
        apply(&core, &registry, &puts).await;
        let deletes = [
            op("thing", "t-1", 2000, None),
            op("thing", "t-2", 2000, None),
        ];
        let outcome = apply(&core, &registry, &deletes).await;

        assert_eq!(outcome.changed.into_iter().collect::<Vec<_>>(), ["thing"]);
        let table = registry.table_of("thing").unwrap();
        assert!(read_row(db, table, "t-1").await.unwrap().is_some());
        assert!(read_row(db, table, "t-2").await.unwrap().is_none());
        let kept = load_row_state(db, "thing", "t-1").await.unwrap().unwrap();
        assert!(!kept.deleted && kept.synced_hash.is_empty());

        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["thing"]), None)
            .await
            .unwrap();
        let pushed: Vec<_> = changes
            .ops
            .iter()
            .map(|op| (op.entity_type.as_str(), op.entity_id.as_str(), op.deleted))
            .collect();
        assert_eq!(pushed, [("thing", "t-1", false)]);
    }

    /// A build that syncs one more column (with a default) publishes no row
    /// nobody changed, and still the row changed here before it came.
    #[tokio::test]
    async fn a_new_synced_column_republishes_no_row() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        let puts = [
            op("thing", "t-1", 1000, Some(json!({ "name": "one" }))),
            op("thing", "t-2", 1000, Some(json!({ "name": "two" }))),
        ];
        apply(&core, &registry, &puts).await;
        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["thing"]), None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
        assert_eq!(
            settings::get(db, "sync_row_shape:thing").await.as_deref(),
            Some("name;")
        );

        sqlx::query("UPDATE things SET name = 'two, edited' WHERE id = 't-2'")
            .execute(db)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE things ADD COLUMN color TEXT NOT NULL DEFAULT 'grey'")
            .execute(db)
            .await
            .unwrap();
        let mut wider = Registry::new();
        wider.add("things", |registry| {
            registry.table(
                TableSpec::plain("thing", "things", &["name", "color"]),
                Hooks::default(),
            )
        });
        let wider = wider.finish(&PLAN).unwrap();
        let tables = wider.rows(&["thing"]);

        let changes = collect_local_changes(&core, &mut clock, &tables, None)
            .await
            .unwrap();
        let pushed: Vec<_> = changes
            .ops
            .iter()
            .map(|op| (op.entity_id.as_str(), op.payload.clone()))
            .collect();
        assert_eq!(
            pushed,
            [("t-2", json!({ "name": "two, edited", "color": "grey" }))]
        );
        assert_eq!(
            settings::get(db, "sync_row_shape:thing").await.as_deref(),
            Some("color,name;")
        );
        for st in &changes.states {
            save_row_state(db, st).await.unwrap();
        }
        let changes = collect_local_changes(&core, &mut clock, &tables, None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);

        // The new column changes like any other once it is synced.
        sqlx::query("UPDATE things SET color = 'red' WHERE id = 't-1'")
            .execute(db)
            .await
            .unwrap();
        let changes = collect_local_changes(&core, &mut clock, &tables, None)
            .await
            .unwrap();
        let pushed: Vec<_> = changes.ops.iter().map(|op| op.entity_id.as_str()).collect();
        assert_eq!(pushed, ["t-1"]);
    }

    /// An edit made after the collect, before the apply of the same cycle,
    /// is neither written over by a newer remote op nor deleted by a
    /// tombstone: the next collect publishes it. A row nobody changed here
    /// takes the op as before.
    #[tokio::test]
    async fn a_row_changed_since_the_collect_is_not_overwritten() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        let puts = [
            op("thing", "t-1", 1000, Some(json!({ "name": "one" }))),
            op("thing", "t-2", 1000, Some(json!({ "name": "two" }))),
            op("thing", "t-3", 1000, Some(json!({ "name": "three" }))),
            op("thing", "t-4", 1000, Some(json!({ "name": "four" }))),
        ];
        apply(&core, &registry, &puts).await;
        for statement in [
            "UPDATE things SET name = 'one, mine' WHERE id = 't-1'",
            "UPDATE things SET name = 'two, mine' WHERE id = 't-2'",
            "DELETE FROM things WHERE id = 't-4'",
        ] {
            sqlx::query(statement).execute(db).await.unwrap();
        }
        let newer = [
            op("thing", "t-1", 2000, Some(json!({ "name": "one, theirs" }))),
            op("thing", "t-2", 2000, None),
            op(
                "thing",
                "t-3",
                2000,
                Some(json!({ "name": "three, theirs" })),
            ),
            op(
                "thing",
                "t-4",
                2000,
                Some(json!({ "name": "four, theirs" })),
            ),
        ];
        let outcome = apply(&core, &registry, &newer).await;
        assert_eq!(outcome.retry, None);

        let names: Vec<(String, String)> =
            sqlx::query_as("SELECT id, name FROM things ORDER BY id")
                .fetch_all(db)
                .await
                .unwrap();
        let names: Vec<(&str, &str)> = names
            .iter()
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("t-1", "one, mine"),
                ("t-2", "two, mine"),
                ("t-3", "three, theirs")
            ]
        );
        let kept = load_row_state(db, "thing", "t-1").await.unwrap().unwrap();
        assert_eq!(kept.head_hlc.map(|h| h.wall_ms), Some(1000));

        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["thing"]), None)
            .await
            .unwrap();
        let mut pushed: Vec<_> = changes
            .ops
            .iter()
            .map(|op| (op.entity_id.as_str(), op.deleted, op.payload.clone()))
            .collect();
        pushed.sort_by(|a, b| a.0.cmp(b.0));
        assert_eq!(
            pushed,
            [
                ("t-1", false, json!({ "name": "one, mine" })),
                ("t-2", false, json!({ "name": "two, mine" })),
                ("t-4", true, json!({})),
            ]
        );
        assert!(changes.ops.iter().all(|op| op.hlc.wall_ms > 2000));
    }

    #[tokio::test]
    async fn the_owner_hears_of_each_row_sync_wrote_or_removed() {
        let (core, registry, _dir) = setup().await;
        let puts = [
            op("thing", "t-1", 1000, Some(json!({ "name": "kept" }))),
            op("thing", "t-2", 1000, Some(json!({ "name": "gone" }))),
        ];
        apply(&core, &registry, &puts).await;
        // Older than what is here: not applied, not heard.
        apply(
            &core,
            &registry,
            &[op("thing", "t-1", 500, Some(json!({ "name": "old" })))],
        )
        .await;
        let deletes = [
            op("thing", "t-1", 2000, None),
            op("thing", "t-2", 2000, None),
        ];
        apply(&core, &registry, &deletes).await;
        assert_eq!(
            settings::get(&core.db, "heard").await.as_deref(),
            Some("t-1:here t-2:here t-1:here t-2:gone ")
        );
    }

    /// Spec 10.2: a label is taken as its key names it, and what a device
    /// only took from sync it does not publish again.
    #[tokio::test]
    async fn a_label_names_what_its_key_names_and_is_not_sent_back() {
        let (core, registry, _dir) = setup().await;
        let label = registry.table_of("label").unwrap();
        let ops = [
            op(
                "label",
                "workspace:w-1",
                1000,
                Some(json!({ "kind": "profile", "id": "p-9", "name": null, "color": "#f80" })),
            ),
            op(
                "label",
                "profile:p-1",
                1000,
                Some(json!({ "kind": "profile", "id": "p-1", "name": "Shop",
                             "parent_kind": "workspace", "parent_id": "w-1", "color": null })),
            ),
        ];
        let host = Host::States(&NoStates);
        let outcome = apply_ops(&host, &core, &[label], &ops).await.unwrap();
        assert!(outcome.changed.contains("label"));
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT key || ' ' || kind || ' ' || id || ' ' || name || ' ' ||
                    coalesce(parent_kind, '-') || ' ' || coalesce(parent_id, '-') || ' ' ||
                    coalesce(color, '-')
             FROM labels ORDER BY key",
        )
        .fetch_all(&core.db)
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                "profile:p-1 profile p-1 Shop workspace w-1 -",
                "workspace:w-1 workspace w-1  - - #f80",
            ]
        );

        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &[label], None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);

        apply_ops(
            &host,
            &core,
            &[label],
            &[op("label", "profile:p-1", 2000, None)],
        )
        .await
        .unwrap();
        let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM labels")
            .fetch_all(&core.db)
            .await
            .unwrap();
        assert_eq!(keys, ["workspace:w-1"]);
        let changes = collect_local_changes(&core, &mut clock, &[label], None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
    }

    /// A local tag `t-here` named "work", synced at `wall_ms`.
    async fn local_tag(core: &Core, registry: &Registry, color: &str, wall_ms: u64) {
        let db = &core.db;
        sqlx::query("INSERT INTO tags (id, name, color) VALUES ('t-here', 'work', ?)")
            .bind(color)
            .execute(db)
            .await
            .unwrap();
        let table = registry.table_of("tag").unwrap();
        let row = read_row(db, table, "t-here").await.unwrap().unwrap();
        save_row_state(
            db,
            &RowSyncState {
                entity: "tag".into(),
                id: "t-here".into(),
                head_hlc: Some(Hlc {
                    wall_ms,
                    counter: 0,
                    device_id: "here".into(),
                }),
                synced_hash: payload_hash(&row),
                deleted: false,
            },
        )
        .await
        .unwrap();
    }

    async fn tag_color(core: &Core) -> Option<String> {
        sqlx::query_scalar("SELECT color FROM tags WHERE id = 't-here'")
            .fetch_optional(&core.db)
            .await
            .unwrap()
    }

    /// Audit A2-16: a row of another id with the same unique key writes over
    /// the local twin only when it is newer (LWW), and never over an edit
    /// made here since the twin was synced; the twin's clock never goes back.
    #[tokio::test]
    async fn a_twin_takes_the_values_of_a_newer_op_only() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        local_tag(&core, &registry, "red", 2000).await;

        let older = op(
            "tag",
            "t-there",
            1000,
            Some(json!({ "name": "work", "color": "blue" })),
        );
        apply(&core, &registry, &[older]).await;
        assert_eq!(tag_color(&core).await.as_deref(), Some("red"));
        let twin = load_row_state(db, "tag", "t-here").await.unwrap().unwrap();
        assert_eq!(twin.head_hlc.unwrap().wall_ms, 2000);
        let alias = load_row_state(db, "tag", "t-there").await.unwrap().unwrap();
        assert!(alias.deleted);

        let newer = op(
            "tag",
            "t-there",
            3000,
            Some(json!({ "name": "work", "color": "green" })),
        );
        apply(&core, &registry, &[newer]).await;
        assert_eq!(tag_color(&core).await.as_deref(), Some("green"));
        let twin = load_row_state(db, "tag", "t-here").await.unwrap().unwrap();
        assert_eq!(twin.head_hlc.unwrap().wall_ms, 3000);
        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["tag"]), None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);

        sqlx::query("UPDATE tags SET color = 'pink' WHERE id = 't-here'")
            .execute(db)
            .await
            .unwrap();
        let later = op(
            "tag",
            "t-there",
            4000,
            Some(json!({ "name": "work", "color": "black" })),
        );
        apply(&core, &registry, &[later]).await;
        assert_eq!(tag_color(&core).await.as_deref(), Some("pink"));
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["tag"]), None)
            .await
            .unwrap();
        let pushed: Vec<_> = changes
            .ops
            .iter()
            .map(|op| (op.entity_id.as_str(), op.deleted, op.hlc.wall_ms > 4000))
            .collect();
        assert_eq!(pushed, [("t-here", false, true)]);
    }

    /// Audit A2-16: the tombstone of an id a local twin took in deletes the
    /// twin (LWW against its state), and the next collect publishes the
    /// twin's own tombstone for the devices that know it by its id; an
    /// older tombstone leaves a newer twin alone.
    #[tokio::test]
    async fn the_tombstone_of_an_absorbed_id_deletes_its_twin_everywhere() {
        let (core, registry, _dir) = setup().await;
        let db = &core.db;
        local_tag(&core, &registry, "red", 2000).await;
        let put = op(
            "tag",
            "t-there",
            1000,
            Some(json!({ "name": "work", "color": "blue" })),
        );
        apply(&core, &registry, &[put]).await;

        // Older than the twin: it stays.
        apply(&core, &registry, &[op("tag", "t-there", 1500, None)]).await;
        assert_eq!(tag_color(&core).await.as_deref(), Some("red"));
        assert!(settings::get(db, TWINS_KEY).await.is_none());

        // Taken in again, then deleted on the device it came from.
        let put = op(
            "tag",
            "t-there",
            2500,
            Some(json!({ "name": "work", "color": "blue" })),
        );
        apply(&core, &registry, &[put]).await;
        assert_eq!(tag_color(&core).await.as_deref(), Some("blue"));
        assert!(settings::get(db, TWINS_KEY).await.is_some());
        let outcome = apply(&core, &registry, &[op("tag", "t-there", 5000, None)]).await;
        assert!(outcome.changed.contains("tag"));
        assert_eq!(tag_color(&core).await, None);
        assert!(settings::get(db, TWINS_KEY).await.is_none());
        let alias = load_row_state(db, "tag", "t-there").await.unwrap().unwrap();
        assert!(alias.deleted);
        assert_eq!(alias.head_hlc.unwrap().wall_ms, 5000);

        let mut clock = HlcClock::new("here", None);
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["tag"]), None)
            .await
            .unwrap();
        let pushed: Vec<_> = changes
            .ops
            .iter()
            .map(|op| (op.entity_id.as_str(), op.deleted, op.hlc.wall_ms > 5000))
            .collect();
        assert_eq!(pushed, [("t-here", true, true)]);
        save_states(db, &changes.states).await;
        let changes = collect_local_changes(&core, &mut clock, &registry.rows(&["tag"]), None)
            .await
            .unwrap();
        assert!(changes.ops.is_empty(), "{:?}", changes.ops);
    }

    async fn save_states(db: &Pool<Sqlite>, states: &[RowSyncState]) {
        for st in states {
            save_row_state(db, st).await.unwrap();
        }
    }

    // ── The move to the successor of the vault (`join::move_to_successor`,
    //    internal/cloud-recovery.md 14.3, 14.10) ───────────────────────────

    use crate::config::{self, CloudCredentials, Successor, SyncConfig, CLOUD_SLOT_TURN};
    use crate::SyncManager;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use veydan_sync::carry::{self, Book, Compare, NoLedger};
    use veydan_sync::keys::MANIFEST_KEY;
    use veydan_sync::rooted::catalogue_of;
    use veydan_sync::{Engine, LocalDir, Manifest, RequestSigner, Rooted, SignFuture, Storage, Vmk};

    /// The tables of the lock, as the shell gives them to a product.
    const LOCK: Schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };

    struct Signs;

    impl RequestSigner for Signs {
        fn authorization<'a>(&'a self, _: &'a str, _: &'a str, _: Option<[u8; 32]>, _: u64) -> SignFuture<'a> {
            Box::pin(async { Ok("Nostr e30=".to_string()) })
        }
    }

    /// The module `cloud` of the tests: it vouches for the successor it is
    /// told to, and counts how often it is asked.
    #[derive(Default)]
    struct Vouches {
        answer: Mutex<Option<(Vmk, Vec<String>, u32)>>,
        asked: AtomicUsize,
    }

    impl CloudCredentials for Vouches {
        fn signer(&self) -> Arc<dyn RequestSigner> {
            Arc::new(Signs)
        }
        fn refresh_hosts(&self) -> BoxFuture<'_, CmdResult<()>> {
            Box::pin(async { Ok(()) })
        }
        fn passphrase(&self) -> BoxFuture<'_, CmdResult<zeroize::Zeroizing<String>>> {
            Box::pin(async { Ok(zeroize::Zeroizing::new("derived".to_string())) })
        }
        fn successor<'a>(
            &'a self,
            _storage: &'a dyn Storage,
            _manifest: &'a Manifest,
            _from: &'a str,
        ) -> BoxFuture<'a, CmdResult<Successor>> {
            Box::pin(async move {
                self.asked.fetch_add(1, Ordering::SeqCst);
                match self.answer.lock().unwrap().clone() {
                    Some((vmk, ancestors, moves)) => Ok(Successor { vmk, ancestors, moves }),
                    None => Err(AppError::other("vault_needs_confirm")),
                }
            })
        }
    }

    /// A device of the tests: its data, its sync, a storage that is a folder.
    struct Device {
        core: Core,
        sync: SyncManager,
        _dir: tempfile::TempDir,
    }

    impl Device {
        async fn new(storage: &Path) -> Device {
            // A whole cycle reads every table of the plan: the key row of
            // the lock too.
            let (core, registry, dir) =
                setup_with(&[veydan_core::SCHEMA, crate::SCHEMA, LOCK, THINGS]).await;
            let cfg = SyncConfig {
                enabled: true,
                backend: "folder".into(),
                folder_path: storage.to_string_lossy().into_owned(),
                ..SyncConfig::default()
            };
            config::save_config(&core.db, &cfg).await.unwrap();
            let sync = SyncManager::new(registry);
            sync.mark_ready();
            Device { core, sync, _dir: dir }
        }

        async fn bind(&self, vault_id: &str, vmk: &Vmk) {
            crate::join::bind(&self.core.db, self.sync.registry(), vault_id, vmk).await.unwrap();
        }

        async fn cycle(&self) -> CmdResult<Vec<String>> {
            crate::cycle(Host::States(&NoStates), &self.core, &self.sync).await
        }

        /// Two cycles: what the first applied or held back, the second sends.
        async fn sync(&self) {
            self.cycle().await.unwrap();
            self.cycle().await.unwrap();
        }

        async fn run(&self, statement: &str) {
            sqlx::query(sqlx::AssertSqlSafe(statement.to_string())).execute(&self.core.db).await.unwrap();
        }

        async fn things(&self) -> Vec<(String, String)> {
            sqlx::query_as("SELECT id, name FROM things ORDER BY id").fetch_all(&self.core.db).await.unwrap()
        }

        async fn bound(&self) -> (String, String) {
            let binding = config::load_binding(&self.core.db).await.unwrap();
            (binding.vault_id, config::load_root(&self.core.db).await)
        }
    }

    fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
        rows.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect()
    }

    async fn everything(storage: &dyn Storage, prefix: &str) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for key in storage.list(prefix).await.unwrap() {
            out.insert(key.clone(), storage.get(&key).await.unwrap().unwrap());
        }
        out
    }

    /// The old vault at the root of a folder with two devices on it, and
    /// what makes it anew in a catalogue of the same folder.
    struct Moving {
        folder: tempfile::TempDir,
        old: (String, Vmk),
        new: (String, Vmk),
        catalogue: String,
        book: Book,
        a: Device,
        b: Device,
        module: Arc<Vouches>,
    }

    impl Moving {
        fn root(&self) -> LocalDir {
            LocalDir::new(self.folder.path())
        }

        fn old_engine(&self) -> Engine {
            Engine::with_key(Box::new(self.root()), &self.old.1, &self.old.0, "carry")
        }

        fn new_engine(&self) -> Engine {
            let folder = Rooted::new(Arc::new(self.root()), &catalogue_of(&self.catalogue)).unwrap();
            Engine::with_key(Box::new(folder), &self.new.1, &self.new.0, "carry")
        }

        /// Four things made on `a`, synced to both devices.
        async fn new() -> Moving {
            let folder = tempfile::tempdir().unwrap();
            let (engine, vmk) =
                Engine::create(Box::new(LocalDir::new(folder.path())), "of the old vault", "maker").await.unwrap();
            let old = (engine.vault_id().to_string(), vmk);
            let (a, b) = (Device::new(folder.path()).await, Device::new(folder.path()).await);
            a.bind(&old.0, &old.1).await;
            b.bind(&old.0, &old.1).await;
            for n in 1..=4 {
                a.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
            }
            a.sync().await;
            b.sync().await;
            assert_eq!(b.things().await.len(), 4);
            // The new vault: its manifest in a catalogue, nothing else yet.
            let catalogue = Manifest::new_vault_id();
            let new_id = Manifest::new_vault_id();
            let storage = Rooted::new(Arc::new(LocalDir::new(folder.path())), &catalogue_of(&catalogue)).unwrap();
            let id = new_id.clone();
            let (_, new_vmk) =
                Engine::create_with(Box::new(storage), "carry", move || Manifest::create_with_id(&id, "of the new vault"))
                    .await
                    .unwrap();
            let module = Arc::new(Vouches::default());
            *module.answer.lock().unwrap() = Some((new_vmk.clone(), vec![old.0.clone()], 1));
            Moving { folder, old, new: (new_id, new_vmk), catalogue, book: Book::default(), a, b, module }
        }

        /// One round of the carry, and the table of names.
        async fn carry(&mut self) {
            let (from, to) = (self.old_engine(), self.new_engine());
            let round = carry::round(&from, &to, &mut self.book, &mut NoLedger, &mut |_| {}).await.unwrap();
            assert!(round.broken.is_empty(), "{round:?}");
            to.write_names(&self.book.table(None)).await.unwrap();
        }

        /// The one write of the switch: the manifest of the root becomes a
        /// pointer to the catalogue, a manifest that opens with nothing.
        async fn switch(&self) {
            let (pointer, _) = Manifest::create_with_id(&self.catalogue, "thrown away").unwrap();
            self.root().put(MANIFEST_KEY, &pointer.to_json().unwrap()).await.unwrap();
        }

        /// The latest of every thing in the new vault: its name, or none
        /// for a tombstone.
        async fn in_the_new_vault(&self) -> BTreeMap<String, Option<String>> {
            let read = self.new_engine().read_every_log().await.unwrap();
            assert!(read.broken.is_empty());
            read.ops
                .iter()
                .filter(|op| op.entity_type == "thing")
                .map(|op| (op.entity_id.clone(), (!op.deleted).then(|| op.payload["name"].as_str().unwrap().to_string())))
                .collect()
        }
    }

    fn named(rows: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        rows.iter().map(|(id, name)| (id.to_string(), name.map(str::to_string))).collect()
    }

    /// A cycle that runs when the app comes to stand still for an update
    /// the network asks for stops at a step boundary: nothing goes out, and
    /// what it did not send goes with the first cycle after the lift.
    #[tokio::test]
    async fn a_running_cycle_stops_when_the_app_stands_still_and_sends_it_all_after() {
        let folder = tempfile::tempdir().unwrap();
        let (engine, vmk) =
            Engine::create(Box::new(LocalDir::new(folder.path())), "a vault", "maker").await.unwrap();
        let id = engine.vault_id().to_string();
        let (a, b) = (Device::new(folder.path()).await, Device::new(folder.path()).await);
        a.bind(&id, &vmk).await;
        b.bind(&id, &vmk).await;
        a.run("INSERT INTO things (id, name) VALUES ('t-1', 'one')").await;
        let before = everything(&LocalDir::new(folder.path()), "devices/").await;

        a.sync.stand_still(true);
        let stopped = a.cycle().await.unwrap_err();
        assert!(stopped.to_string().contains(crate::STILL_FOR_UPDATE), "{stopped}");
        assert_eq!(everything(&LocalDir::new(folder.path()), "devices/").await, before, "nothing sent");

        // The pull of a cycle under way gives way at once.
        let pull = tokio::time::timeout(std::time::Duration::from_secs(5), a.sync.stood_still());
        pull.await.expect("a standing app wakes the pull at once");

        a.sync.stand_still(false);
        a.sync().await;
        b.sync().await;
        assert_eq!(b.things().await, pairs(&[("t-1", "one")]));
    }

    /// A cycle that came past its pull when the app stood still for an
    /// update: the collection, the card of this device and the list of
    /// devices wait — nothing more goes to the storage.
    #[tokio::test]
    async fn the_end_of_a_cycle_leaves_the_storage_alone_while_the_app_stands_still() {
        let folder = tempfile::tempdir().unwrap();
        let (engine, _vmk) =
            Engine::create(Box::new(LocalDir::new(folder.path())), "a vault", "maker").await.unwrap();
        let device = Device::new(folder.path()).await;
        let cfg = SyncConfig { device_name: "laptop".into(), ..SyncConfig::default() };
        let named = |cards: Vec<(String, String)>| cards.iter().any(|(_, name)| name == "laptop");
        let host = Host::States(&NoStates);
        let (db, registry) = (&device.core.db, device.sync.registry());
        let mut warnings = Vec::new();
        device.sync.stand_still(true);
        crate::cycle::housekeeping(&host, &engine, db, registry, &device.sync, &cfg, true, &mut warnings)
            .await
            .unwrap();
        assert!(!named(engine.list_device_cards().await.unwrap()), "no card goes out");
        assert!(settings::get(db, "sync_devices").await.is_none());

        device.sync.stand_still(false);
        crate::cycle::housekeeping(&host, &engine, db, registry, &device.sync, &cfg, true, &mut warnings)
            .await
            .unwrap();
        assert!(named(engine.list_device_cards().await.unwrap()));
        assert!(settings::get(&device.core.db, "sync_devices").await.is_some());
    }

    /// The pull waits for the app to stand still, woken from elsewhere: the
    /// wait is pending when polled, and the stand-still wakes it.
    #[tokio::test]
    async fn the_pull_is_woken_when_the_app_comes_to_stand_still() {
        let sync = SyncManager::new(Registry::new());
        let waiting = sync.stood_still();
        tokio::pin!(waiting);
        let pending = tokio::select! {
            biased;
            _ = &mut waiting => false,
            _ = std::future::ready(()) => true,
        };
        assert!(pending, "nothing stands still yet");
        sync.stand_still(true);
        tokio::time::timeout(std::time::Duration::from_secs(5), waiting).await.unwrap();
    }

    /// An edit, a deletion and a new row made before the switch and not
    /// sent reach the successor; the device stays the device it was.
    #[tokio::test]
    async fn a_follower_keeps_its_unsynced_edits() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let mut m = Moving::new().await;
        config::register_sync_cloud_credentials(m.module.clone());
        m.b.run("UPDATE things SET name = 'three, by b' WHERE id = 't-3'").await;
        m.b.sync().await;
        m.carry().await;
        assert_eq!(carry::verify(&m.old_engine(), &m.new_engine(), &m.book, Compare::Same).await.unwrap(), Vec::<String>::new());
        // Not sent: `a` has not run a cycle since.
        m.a.run("UPDATE things SET name = 'one, by a' WHERE id = 't-1'").await;
        m.a.run("DELETE FROM things WHERE id = 't-2'").await;
        m.a.run("INSERT INTO things (id, name) VALUES ('t-5', 'thing 5')").await;
        let device = config::device_id(&m.a.core.db).await.unwrap();
        m.switch().await;
        let old_objects = everything(&m.root(), "devices/").await;
        // A mark of the module on the vault before goes with the move.
        settings::set(&m.a.core.db, config::PQ_UNVERIFIED_KEY, "{}").await.unwrap();
        // A forget goes along, without the times of the server of the vault
        // before (`devices::rebased_forgot`).
        let forgot = veydan_sync::Forgot { id: "dead".into(), at: 5, seq: Some(3), card_at: Some(4), written: Some(9) };
        settings::set_json(&m.a.core.db, crate::devices::FORGOT_KEY, std::slice::from_ref(&forgot)).await.unwrap();

        m.a.sync().await;
        assert_eq!(
            crate::devices::load_forgot(&m.a.core.db).await,
            vec![veydan_sync::Forgot { written: None, ..forgot }],
            "the forget goes along, told there by the seq and the card"
        );
        assert_eq!(m.a.bound().await, (m.new.0.clone(), m.catalogue.clone()));
        assert_eq!(settings::get(&m.a.core.db, config::PQ_UNVERIFIED_KEY).await, None, "the mark of the vault before");
        assert_eq!(config::device_id(&m.a.core.db).await.unwrap(), device, "the device keeps its id");
        let past = config::load_past(&m.a.core.db).await;
        assert_eq!(past.bound, [m.old.0.clone(), m.new.0.clone()]);
        assert_eq!(past.superseded, [m.old.0.clone()]);
        assert_eq!(m.module.asked.load(Ordering::SeqCst), 1, "asked once: the next cycle finds the vault in its place");
        let expected = [("t-1", "one, by a"), ("t-3", "three, by b"), ("t-4", "thing 4"), ("t-5", "thing 5")];
        assert_eq!(m.a.things().await, pairs(&expected));
        assert_eq!(
            m.in_the_new_vault().await,
            named(&[
                ("t-1", Some("one, by a")),
                ("t-2", None),
                ("t-3", Some("three, by b")),
                ("t-4", Some("thing 4")),
                ("t-5", Some("thing 5")),
            ])
        );
        // Nothing went to the old vault after the switch.
        assert_eq!(everything(&m.root(), "devices/").await, old_objects);
        // The other device follows and has the same.
        m.b.sync().await;
        assert_eq!(m.b.bound().await, (m.new.0.clone(), m.catalogue.clone()));
        assert_eq!(m.b.things().await, pairs(&expected));
        assert_eq!(everything(&m.root(), "devices/").await, old_objects);
        // The first device's log goes on in the successor under its id.
        let logs = m.root().list(&format!("{}/devices/{device}/log/", catalogue_of(&m.catalogue))).await.unwrap();
        assert_eq!(logs.len(), 2, "the file carried and the one written after the move: {logs:?}");
        config::unregister_sync_cloud_credentials();
    }

    /// A file a device wrote to the old vault after the last round of the
    /// carry. One way it reaches the successor is the creator's next round
    /// (the tail); the other, when the old vault is already gone, is the
    /// device itself: a row it knows to be newer than the successor has it
    /// is published again.
    #[tokio::test]
    async fn a_chunk_written_to_the_old_vault_after_the_switch_is_not_lost() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let expected = [("t-1", "one, by a"), ("t-2", "thing 2"), ("t-3", "three, by b")];
        let in_the_vault = named(&[
            ("t-1", Some("one, by a")),
            ("t-2", Some("thing 2")),
            ("t-3", Some("three, by b")),
            ("t-4", None),
        ]);
        for by_the_tail in [true, false] {
            let mut m = Moving::new().await;
            config::register_sync_cloud_credentials(m.module.clone());
            m.carry().await;
            // After the last round, both devices write to the old vault.
            m.a.run("UPDATE things SET name = 'one, by a' WHERE id = 't-1'").await;
            m.a.sync().await;
            m.b.run("UPDATE things SET name = 'three, by b' WHERE id = 't-3'").await;
            m.b.run("DELETE FROM things WHERE id = 't-4'").await;
            m.b.sync().await;
            m.switch().await;
            assert_eq!(m.in_the_new_vault().await.get("t-1"), Some(&Some("thing 1".to_string())), "the successor is behind");
            if by_the_tail {
                m.carry().await;
                assert_eq!(m.in_the_new_vault().await, in_the_vault, "by the tail");
            } else {
                // The old vault is deleted before any device has moved.
                let root = m.root();
                for key in root.list("devices/").await.unwrap() {
                    root.delete(&key).await.unwrap();
                }
            }
            m.a.sync().await;
            m.b.sync().await;
            m.a.sync().await;
            assert_eq!(m.a.bound().await.0, m.new.0);
            assert_eq!(m.b.bound().await.0, m.new.0);
            assert_eq!(m.in_the_new_vault().await, in_the_vault, "by the tail: {by_the_tail}");
            assert_eq!(m.a.things().await, pairs(&expected), "by the tail: {by_the_tail}");
            assert_eq!(m.b.things().await, pairs(&expected), "by the tail: {by_the_tail}");
            config::unregister_sync_cloud_credentials();
        }
    }

    /// A device only moves forward (C3): a root that points back, to a
    /// vault that does not name the device's own among its ancestors, or to
    /// one made anew no more times than its own ends the cycle with the
    /// word, the binding and the states as they were and no write anywhere.
    /// A successor whose read stops at a broken file of a log is not moved
    /// to: the cycle ends with the word, the binding and the states stay,
    /// nothing is written; once it reads whole the device moves (third
    /// review, D3).
    #[tokio::test]
    async fn a_device_does_not_move_to_a_successor_that_does_not_read_whole() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let mut m = Moving::new().await;
        config::register_sync_cloud_credentials(m.module.clone());
        m.carry().await;
        m.switch().await;
        let logs = format!("{}/devices/", catalogue_of(&m.catalogue));
        let key = everything(&m.root(), &logs)
            .await
            .into_keys()
            .find(|k| k.contains("/log/"))
            .expect("a file of a log in the new vault");
        let whole = m.root().get(&key).await.unwrap().unwrap();
        m.root().put(&key, b"not a file of a log").await.unwrap();
        let written = everything(&m.root(), "").await;
        let bound = m.a.bound().await;
        let word = m.a.cycle().await.map_err(|e| e.to_string()).unwrap_err();
        assert!(word.contains(config::WORD_SUCCESSOR_UNREAD), "{word}");
        assert_eq!(m.a.bound().await, bound);
        assert_eq!(bound.0, m.old.0);
        assert_eq!(everything(&m.root(), "").await, written, "nothing is written");
        // Whole again: the device moves.
        m.root().put(&key, &whole).await.unwrap();
        m.a.sync().await;
        assert_eq!(m.a.bound().await.0, m.new.0);
    }

    /// A successor that never reads whole is waited for as the first read
    /// after a join is — 5 cycles here — and then the word is
    /// `vault_successor_broken`: no move with a loss, the binding and what
    /// was changed here stay, and the successor is read again once a day,
    /// not every cycle (fourth review, finding 7).
    #[tokio::test]
    async fn a_successor_that_never_reads_whole_is_waited_for_a_bounded_time() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let mut m = Moving::new().await;
        config::register_sync_cloud_credentials(m.module.clone());
        m.carry().await;
        m.switch().await;
        let logs = format!("{}/devices/", catalogue_of(&m.catalogue));
        let key = everything(&m.root(), &logs)
            .await
            .into_keys()
            .find(|k| k.contains("/log/"))
            .expect("a file of a log in the new vault");
        let whole = m.root().get(&key).await.unwrap().unwrap();
        m.root().put(&key, b"not a file of a log").await.unwrap();
        let written = everything(&m.root(), "").await;
        let words = words_of_cycles(&m, 6).await;
        assert!(words[..4].iter().all(|w| w.contains(config::WORD_SUCCESSOR_UNREAD)), "{words:?}");
        assert!(words[4..].iter().all(|w| w.contains(config::WORD_SUCCESSOR_BROKEN)), "{words:?}");
        assert_eq!(m.a.bound().await.0, m.old.0, "no move with a loss");
        assert_eq!(everything(&m.root(), "").await, written, "nothing is written");
        // Whole again, within the day: not read yet.
        m.root().put(&key, &whole).await.unwrap();
        let word = m.a.cycle().await.map_err(|e| e.to_string()).unwrap_err();
        assert!(word.contains(config::WORD_SUCCESSOR_BROKEN), "{word}");
        assert_eq!(m.a.bound().await.0, m.old.0);
        // A day later it is read, and the device moves.
        let db = &m.a.core.db;
        let mut unread: crate::join::Unread = settings::get_json(db, crate::join::SUCCESSOR_UNREAD).await.unwrap();
        unread.last_ms -= 25 * 3600 * 1000;
        settings::set_json(db, crate::join::SUCCESSOR_UNREAD, &unread).await.unwrap();
        m.a.sync().await;
        assert_eq!(m.a.bound().await.0, m.new.0);
        assert_eq!(settings::get(db, crate::join::SUCCESSOR_UNREAD).await, None);
    }

    /// The words of `n` cycles of device A.
    async fn words_of_cycles(m: &Moving, n: usize) -> Vec<String> {
        let mut words = Vec::new();
        for _ in 0..n {
            words.push(m.a.cycle().await.map_err(|e| e.to_string()).unwrap_err());
        }
        words
    }

    #[tokio::test]
    async fn a_device_never_moves_back() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let mut m = Moving::new().await;
        config::register_sync_cloud_credentials(m.module.clone());
        m.carry().await;
        m.switch().await;
        m.a.sync().await;
        let bound = m.a.bound().await;
        assert_eq!(bound.0, m.new.0);
        let db = &m.a.core.db;
        let states = || async {
            let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
                "SELECT entity_type, entity_id, head_hlc, synced_hash, deleted FROM sync_row_state ORDER BY 1, 2",
            )
            .fetch_all(db)
            .await
            .unwrap();
            rows
        };
        let kept = states().await;
        let asked = m.module.asked.load(Ordering::SeqCst);
        let refused = |e: AppError| e.to_string();

        // The root as it was before the move: the manifest of the old vault.
        let (old_manifest, _) = Manifest::create_with_id(&m.old.0, "of the old vault").unwrap();
        m.root().put(MANIFEST_KEY, &old_manifest.to_json().unwrap()).await.unwrap();
        let word = m.a.cycle().await.map_err(refused).unwrap_err();
        assert!(word.contains("vault id mismatch"), "{word}");

        // A catalogue that holds the old vault, pointed to, and a module
        // that would vouch for anything: refused before it is asked.
        let back = Manifest::new_vault_id();
        let folder = Rooted::new(Arc::new(m.root()), &catalogue_of(&back)).unwrap();
        folder.put(MANIFEST_KEY, &old_manifest.to_json().unwrap()).await.unwrap();
        let (pointer, _) = Manifest::create_with_id(&back, "thrown away").unwrap();
        m.root().put(MANIFEST_KEY, &pointer.to_json().unwrap()).await.unwrap();
        *m.module.answer.lock().unwrap() = Some((m.old.1.clone(), vec![m.new.0.clone()], 2));
        let word = m.a.cycle().await.map_err(refused).unwrap_err();
        assert!(word.contains(config::WORD_ROLLED_BACK), "{word}");
        assert_eq!(m.module.asked.load(Ordering::SeqCst), asked, "a vault behind the device is not even opened");

        // A vault the device never saw, in the catalogue the root points to.
        let third = Manifest::new_vault_id();
        let (third_manifest, third_vmk) = Manifest::create_with_id(&third, "of a third vault").unwrap();
        folder.put(MANIFEST_KEY, &third_manifest.to_json().unwrap()).await.unwrap();
        let cases: [(&str, Vec<String>, u32); 4] = [
            ("its ancestors do not name the vault of the device", vec![m.old.0.clone()], 1),
            ("made anew no more times than the vault of the device", vec![m.new.0.clone()], 1),
            ("a counter that is not the number of its ancestors", vec![m.new.0.clone(), m.old.0.clone()], 5),
            ("no ancestors at all", Vec::new(), 2),
        ];
        let written = everything(&m.root(), "").await;
        for (case, ancestors, moves) in cases {
            *m.module.answer.lock().unwrap() = Some((third_vmk.clone(), ancestors, moves));
            let word = m.a.cycle().await.map_err(refused).unwrap_err();
            assert!(word.contains(config::WORD_ROLLED_BACK), "{case}: {word}");
            assert_eq!(m.a.bound().await, bound, "{case}");
            assert_eq!(states().await, kept, "{case}");
            assert_eq!(everything(&m.root(), "").await, written, "{case}: nothing is written");
        }
        // The module does not vouch (the device cannot open it): its word.
        *m.module.answer.lock().unwrap() = None;
        let word = m.a.cycle().await.map_err(refused).unwrap_err();
        assert!(word.contains("vault_needs_confirm"), "{word}");
        assert_eq!((m.a.bound().await, states().await), (bound.clone(), kept.clone()));

        // No road binds the device to a vault it knows to be behind it.
        let binding = config::VaultBinding { vault_id: m.old.0.clone(), vmk_b64: m.old.1.to_base64() };
        let word = config::save_binding(db, &binding).await.map_err(refused).unwrap_err();
        assert!(word.contains(config::WORD_ROLLED_BACK), "{word}");
        assert_eq!(m.a.bound().await, bound);
        // The past outlives a leave.
        let past = config::load_past(db).await;
        crate::join::leave(db, m.a.sync.registry()).await.unwrap();
        assert_eq!(config::load_past(db).await, past);
        assert!(config::save_binding(db, &binding).await.is_err());

        // The root put right, the other device is where it was: it goes on.
        *m.module.answer.lock().unwrap() = Some((m.new.1.clone(), vec![m.old.0.clone()], 1));
        m.switch().await;
        m.b.sync().await;
        assert_eq!(m.b.bound().await.0, m.new.0);
        config::unregister_sync_cloud_credentials();
    }
}
