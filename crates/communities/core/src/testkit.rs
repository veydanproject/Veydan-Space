// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Fakes of the world a channel lives in, for the tests of the crate: a
//! relay that keeps every event and an inbox per key, blob hosts that can
//! go down or refuse after a number of puts, a clock moved by hand, a
//! secret store in memory, and a `Node` (one device) that pumps what came
//! to it into its `ChannelService`.

use crate::blobs::BlobHosts;
use crate::db::Db;
use crate::service::ChannelService;
use async_trait::async_trait;
use messenger_core::traits::RelayStatusSnapshot;
use messenger_core::{Ack, Clock, MessengerError, Outbound, PubKey, RawEvent, RelayUrl, Result, SecretStore, Timestamp, Transport};
use nostr::key::Keys;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

pub const T0: i64 = 1_760_000_000;
/// The largest event the relays of the project take
/// (`services/server/templates/strfry.conf`, `maxEventSize`).
pub const MAX_EVENT_BYTES: usize = 131_072;
pub const H1: &str = "https://h1.example";
pub const H2: &str = "https://h2.example";
pub const H3: &str = "https://h3.example";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A clock moved by hand, shared by every node of a test.
#[derive(Debug)]
pub struct FakeClock(AtomicI64);

impl FakeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(T0)))
    }

    pub fn advance(&self, secs: i64) {
        self.0.fetch_add(secs, Ordering::SeqCst);
    }

    pub fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    /// The clock at `at` (the bench resumed from a saved state).
    pub fn set(&self, at: i64) {
        self.0.store(at, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp(self.0.load(Ordering::SeqCst))
    }
}

/// The secret store of one device, and the faults a scenario gives it.
#[derive(Default)]
pub struct MemSecrets {
    values: Mutex<HashMap<String, Vec<u8>>>,
    faults: Mutex<Vec<SecretFault>>,
}

/// How a value of the store fails, as the box of the app can: a value under
/// a key that is not open (a replaced key waiting for its PIN: `Storage`),
/// the lock closed (`SecretsLocked`), a value that does not open (`Crypto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Storage,
    Locked,
    Crypto,
}

impl Fault {
    fn error(self, name: &str) -> MessengerError {
        match self {
            Fault::Storage => MessengerError::Storage(format!("{name}: its key waits for the PIN")),
            Fault::Locked => MessengerError::SecretsLocked,
            Fault::Crypto => MessengerError::Crypto(format!("{name}: does not open")),
        }
    }
}

/// One fault of a name: every read of it, or one write after `skip` that pass.
struct SecretFault {
    name: String,
    fault: Fault,
    /// `None`: the reads; `Some(n)`: the write after `n` more that pass, once.
    put_after: Option<usize>,
}

impl MemSecrets {
    /// Everything held (the bench saves it with the state of a phase).
    pub fn dump(&self) -> HashMap<String, Vec<u8>> {
        lock(&self.values).clone()
    }

    pub fn load(&self, all: HashMap<String, Vec<u8>>) {
        *lock(&self.values) = all;
    }

    /// Every read of `name` fails with `fault` until `heal`.
    pub fn fail_reads(&self, name: &str, fault: Fault) {
        lock(&self.faults).push(SecretFault { name: name.to_string(), fault, put_after: None });
    }

    /// The write of `name` after `skip` more that pass fails with `fault`,
    /// once (an interruption half-way through a run of writes).
    pub fn fail_write(&self, name: &str, skip: usize, fault: Fault) {
        lock(&self.faults).push(SecretFault { name: name.to_string(), fault, put_after: Some(skip) });
    }

    /// No fault of `name` any more.
    pub fn heal(&self, name: &str) {
        lock(&self.faults).retain(|f| f.name != name);
    }

    fn read_fault(&self, name: &str) -> Option<MessengerError> {
        lock(&self.faults).iter().find(|f| f.name == name && f.put_after.is_none()).map(|f| f.fault.error(name))
    }

    fn write_fault(&self, name: &str) -> Option<MessengerError> {
        let mut faults = lock(&self.faults);
        let i = faults.iter().position(|f| f.name == name && f.put_after.is_some())?;
        match faults[i].put_after {
            Some(0) => Some(faults.remove(i).fault.error(name)),
            Some(n) => {
                faults[i].put_after = Some(n - 1);
                None
            }
            None => None,
        }
    }
}

#[async_trait]
impl SecretStore for MemSecrets {
    async fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        if let Some(e) = self.read_fault(key) {
            return Err(e);
        }
        Ok(lock(&self.values).get(key).cloned().map(Zeroizing::new))
    }

    async fn put(&self, key: &str, value: &[u8]) -> Result<()> {
        if let Some(e) = self.write_fault(key) {
            return Err(e);
        }
        lock(&self.values).insert(key.to_string(), value.to_vec());
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        lock(&self.values).remove(key);
        Ok(())
    }

    async fn is_unlocked(&self) -> bool {
        true
    }
}

/// The relays of a test: every scoped event in order, and the gift wraps
/// by the key they are for.
#[derive(Default)]
pub struct Relay {
    pub events: Mutex<Vec<serde_json::Value>>,
    pub inbox: Mutex<HashMap<String, Vec<serde_json::Value>>>,
    /// Kinds the relay refuses for now (a publish that fails).
    pub refuse: Mutex<BTreeSet<u16>>,
    /// The most events the relay hands back for one request (strfry: 500).
    pub cap: Mutex<Option<usize>>,
    /// Only the gift wraps to these keys are kept (`None`: all); the rest
    /// are counted by the sender's `Net` and dropped (a bench of a million
    /// issues would hold gigabytes).
    pub keep_inbox: Mutex<Option<BTreeSet<String>>>,
}

impl Relay {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The events of a kind on the relay.
    pub fn of_kind(&self, kind: u16) -> Vec<serde_json::Value> {
        lock(&self.events).iter().filter(|e| e["kind"].as_u64() == Some(u64::from(kind))).cloned().collect()
    }

    /// The epochs (tag `n`) of the epoch events on the relay.
    pub fn epochs(&self) -> Vec<u32> {
        self.of_kind(crate::wire::KIND_EPOCH)
            .iter()
            .filter_map(|e| e["tags"].as_array()?.iter().find(|t| t[0] == "n")?[1].as_str()?.parse().ok())
            .collect()
    }

    /// The epochs of one scope (tag `s`).
    pub fn epochs_of(&self, scope_id: &str) -> Vec<u32> {
        self.of_kind(crate::wire::KIND_EPOCH)
            .iter()
            .filter(|e| e["tags"].as_array().is_some_and(|t| t.iter().any(|t| t[0] == "s" && t[1] == scope_id)))
            .filter_map(|e| e["tags"].as_array()?.iter().find(|t| t[0] == "n")?[1].as_str()?.parse().ok())
            .collect()
    }

    pub fn refuse(&self, kind: u16, on: bool) {
        let mut r = lock(&self.refuse);
        if on {
            r.insert(kind);
        } else {
            r.remove(&kind);
        }
    }
}

/// Does a NIP-01 filter take this event: `kinds`, `ids`, `since`,
/// `until` and every `#x` tag filter.
pub fn matches(filter: &serde_json::Value, e: &serde_json::Value) -> bool {
    let Some(f) = filter.as_object() else { return false };
    for (k, v) in f {
        let ok = match k.as_str() {
            "kinds" => v.as_array().is_some_and(|ks| ks.iter().any(|x| x.as_u64() == e["kind"].as_u64())),
            "ids" => v.as_array().is_some_and(|ids| ids.iter().any(|x| x.as_str() == e["id"].as_str())),
            "since" => e["created_at"].as_i64() >= v.as_i64(),
            "until" => e["created_at"].as_i64() <= v.as_i64(),
            "limit" => true,
            tag if tag.starts_with('#') => {
                let name = &tag[1..];
                let want: Vec<&str> = v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
                e["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t[0].as_str() == Some(name) && t[1].as_str().is_some_and(|x| want.contains(&x))))
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// The transport of one device: everything goes to the shared relay; a
/// note to myself goes to my own inbox. A `Sync` is answered from the
/// relay into `synced` (read at the next pump as history); a
/// `Subscribe` is only written down: every device hears everything.
pub struct Net {
    relay: Arc<Relay>,
    me: PubKey,
    pub sent: AtomicUsize,
    pub subscribed: Mutex<Vec<(String, serde_json::Value)>>,
    pub syncs: Mutex<Vec<serde_json::Value>>,
    /// Every note to an inbox: the recipient and how many relays it
    /// named as the hint.
    pub hints: Mutex<Vec<(String, usize)>>,
    synced: Mutex<Vec<serde_json::Value>>,
    /// Gift wraps sent and their bytes (the JSON of the event), and the
    /// largest of them: the relays of the project take 131 072 bytes at
    /// most (`MAX_EVENT_BYTES`).
    pub wraps: AtomicUsize,
    pub wrap_bytes: AtomicUsize,
    pub wrap_max: AtomicUsize,
    /// Events of a channel published (`PublishScoped`) and their bytes.
    pub scoped: AtomicUsize,
    pub scoped_bytes: AtomicUsize,
}

fn json_len(v: &serde_json::Value) -> usize {
    serde_json::to_string(v).map_or(0, |s| s.len())
}

impl Net {
    /// What the `Sync`s brought since the last call (a pump reads it as
    /// history too), for a test that reads it itself.
    pub fn take_synced(&self) -> Vec<serde_json::Value> {
        lock(&self.synced).drain(..).collect()
    }
}

#[async_trait]
impl Transport for Net {
    async fn send(&self, out: Outbound) -> Result<Ack> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        let relay = RelayUrl::parse("wss://r1.example").ok_or_else(|| MessengerError::Other("relay".into()))?;
        match out {
            Outbound::PublishScoped { event, .. } => {
                let kind = event.json["kind"].as_u64().and_then(|k| u16::try_from(k).ok()).unwrap_or(0);
                if lock(&self.relay.refuse).contains(&kind) {
                    return Ok(Ack { accepted_by: vec![], rejected_by: vec![(relay, "refused".into())] });
                }
                self.scoped.fetch_add(1, Ordering::SeqCst);
                self.scoped_bytes.fetch_add(json_len(&event.json), Ordering::SeqCst);
                lock(&self.relay.events).push(event.json);
            }
            Outbound::PublishToInbox { recipient, event, hint_relays } => {
                if lock(&self.relay.refuse).contains(&crate::notes::KIND_WRAP) {
                    return Ok(Ack { accepted_by: vec![], rejected_by: vec![(relay, "timeout".into())] });
                }
                self.wraps.fetch_add(1, Ordering::SeqCst);
                let len = json_len(&event.json);
                self.wrap_bytes.fetch_add(len, Ordering::SeqCst);
                self.wrap_max.fetch_max(len, Ordering::SeqCst);
                let keep = lock(&self.relay.keep_inbox).as_ref().is_none_or(|k| k.contains(recipient.as_hex()));
                if !keep {
                    return Ok(Ack { accepted_by: vec![relay], rejected_by: vec![] });
                }
                lock(&self.hints).push((recipient.as_hex().to_string(), hint_relays.len()));
                lock(&self.relay.inbox).entry(recipient.as_hex().to_string()).or_default().push(event.json);
            }
            Outbound::PublishOwn { event } => {
                // `KIND_OWN` refused: my own notes do not go for now.
                if lock(&self.relay.refuse).contains(&crate::notes::KIND_OWN) {
                    return Ok(Ack { accepted_by: vec![], rejected_by: vec![(relay, "timeout".into())] });
                }
                lock(&self.relay.inbox).entry(self.me.as_hex().to_string()).or_default().push(event.json);
            }
            Outbound::Subscribe { id, filter, .. } => lock(&self.subscribed).push((id.0, filter.0)),
            Outbound::Sync { filter, .. } => {
                let mut found: Vec<serde_json::Value> = lock(&self.relay.events).iter().filter(|e| matches(&filter.0, e)).cloned().collect();
                found.extend(lock(&self.relay.inbox).values().flatten().filter(|e| matches(&filter.0, e)).cloned());
                found.sort_by_key(|e| std::cmp::Reverse(e["created_at"].as_i64().unwrap_or(0)));
                if let Some(n) = filter.0["limit"].as_u64() {
                    found.truncate(usize::try_from(n).unwrap_or(usize::MAX));
                }
                if let Some(cap) = *lock(&self.relay.cap) {
                    found.truncate(cap);
                }
                lock(&self.syncs).push(filter.0);
                lock(&self.synced).extend(found);
            }
            _ => {}
        }
        Ok(Ack { accepted_by: vec![relay], rejected_by: vec![] })
    }

    fn events(&self) -> tokio::sync::mpsc::Receiver<RawEvent> {
        tokio::sync::mpsc::channel(1).1
    }

    async fn status(&self) -> RelayStatusSnapshot {
        RelayStatusSnapshot::default()
    }
}

/// Blob hosts in memory, with a host that is down and a limit of puts
/// after which every put fails (a crash in the middle of an upload).
#[derive(Default)]
pub struct MemHosts {
    pub blobs: Mutex<HashMap<String, BTreeMap<String, Vec<u8>>>>,
    pub down: Mutex<BTreeSet<String>>,
    pub puts: AtomicUsize,
    pub deletes: AtomicUsize,
    pub gets: AtomicUsize,
    /// The bytes of the puts taken and of the gets that found a blob.
    pub put_bytes: AtomicUsize,
    pub get_bytes: AtomicUsize,
    /// Puts left before every put fails; `None`: no limit.
    pub budget: Mutex<Option<usize>>,
    /// Puts left before every put is refused as a host refuses a key over
    /// its plan (no retry helps); `None`: no limit.
    pub refuse_after: Mutex<Option<usize>>,
    /// Hosts that refuse every put as a host bound to accounts refuses a
    /// key it does not know (vstore §10.2).
    pub refusing: Mutex<BTreeSet<String>>,
    /// Who signed each put, by host: (host, pubkey hex).
    pub signers: Mutex<Vec<(String, String)>>,
    /// Every put waits while this holds a notice (a host that never
    /// answers), until `notify_waiters`.
    pub hang: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Every put takes this long first (a slow host).
    pub put_delay: Mutex<Option<std::time::Duration>>,
    /// Every get waits while this holds a semaphore with no permit (a host
    /// that never answers a read), until it is closed.
    pub get_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// Hosts that are servers of the kit with `MEDIA_UPLOAD_KEY=required`
    /// (wire §9.1): their app key, and whether they take upload keys.
    pub kit: Mutex<HashMap<String, (String, bool)>>,
    /// Upload keys revoked on a host: `(host, label, pubkey)` → when.
    pub revoked: Mutex<HashMap<(String, String, String), i64>>,
    /// Writes a host of the kit refused for the key: (host, pubkey hex).
    pub key_refused: Mutex<Vec<(String, String)>>,
    /// The clock of the world, for the life of an upload key.
    pub clock: Mutex<Option<Arc<FakeClock>>>,
    /// The paths of a host to the blobs they name (`put_at`): host → path
    /// → sha256.
    pub paths: Mutex<HashMap<String, BTreeMap<String, String>>>,
    /// Hosts that serve no paths, as a plain Blossom host (`serves_paths`).
    pub no_paths: Mutex<BTreeSet<String>>,
    /// Of each host, the paths that name each hash (`paths` the other way):
    /// a removal found them by a pass over every path of the host.
    named: Mutex<HashMap<String, HashMap<String, BTreeSet<String>>>>,
    /// Which puts keep their bytes (`None`: every one). The bench of a
    /// month of a history from the join keeps the shards its readers read:
    /// all of them, 33 MB an epoch at 600 000 readers, are 250 GB. A put
    /// left out is counted as any other, and a get of it finds nothing.
    pub keep: Mutex<Option<KeepFn>>,
    /// The type of each blob put typed, by host and hash (the last put).
    pub types: Mutex<HashMap<(String, String), String>>,
}

/// `MemHosts::keep`: whether the bytes of a put are kept.
pub type KeepFn = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

impl MemHosts {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set_down(&self, host: &str, down: bool) {
        let mut d = lock(&self.down);
        if down {
            d.insert(host.to_string());
        } else {
            d.remove(host);
        }
    }

    /// `host` a server of the kit that needs `app_key` (`scoped`: it takes
    /// upload keys too).
    pub fn set_kit(&self, host: &str, app_key: &str, scoped: bool) {
        lock(&self.kit).insert(host.to_string(), (app_key.to_string(), scoped));
    }

    /// Whether a write by `signer` with `key` passes the gate of the kit on
    /// `host` (`upload.js`): the app key, or an upload key of the signer,
    /// alive and not revoked.
    fn passes(&self, signer: &Keys, key: Option<&str>, host: &str) -> bool {
        let Some((app, scoped)) = lock(&self.kit).get(host).cloned() else { return true };
        let pubkey = signer.public_key().to_hex();
        let now = lock(&self.clock).as_ref().map_or(T0, |c| c.now());
        let ok = match key {
            Some(k) if k == app => true,
            Some(k) if scoped && crate::upload_keys::verify(&app, host, k, &pubkey, now) => {
                let p = crate::upload_keys::parse(k).unwrap_or_else(|| unreachable!("verified"));
                lock(&self.revoked).get(&(host.to_string(), p.label, p.pubkey)).is_none_or(|at| p.iat > *at)
            }
            _ => false,
        };
        if !ok {
            lock(&self.key_refused).push((host.to_string(), pubkey));
        }
        ok
    }

    /// `host` a plain Blossom host, which serves no paths (`false`), or
    /// one that does.
    pub fn set_paths(&self, host: &str, serves: bool) {
        let mut n = lock(&self.no_paths);
        if serves {
            n.remove(host);
        } else {
            n.insert(host.to_string());
        }
    }

    /// The hash a host names at `path`.
    pub fn at_path(&self, host: &str, path: &str) -> Option<String> {
        lock(&self.paths).get(host).and_then(|p| p.get(path).cloned())
    }

    /// The bytes a host keeps under `sha256` replaced (a host that lies
    /// about a blob it serves by path, where no hash checks it).
    pub fn tamper(&self, host: &str, sha256: &str, bytes: Vec<u8>) {
        if let Some(b) = lock(&self.blobs).get_mut(host) {
            b.insert(sha256.to_string(), bytes);
        }
    }

    /// The paths of every host (`put_at`), and what `named` keeps of them
    /// rebuilt: the bench resumed from a saved state.
    pub fn set_all_paths(&self, paths: HashMap<String, BTreeMap<String, String>>) {
        let mut named: HashMap<String, HashMap<String, BTreeSet<String>>> = HashMap::new();
        for (host, p) in &paths {
            let n = named.entry(host.clone()).or_default();
            for (path, sha) in p {
                n.entry(sha.clone()).or_default().insert(path.clone());
            }
        }
        *lock(&self.paths) = paths;
        *lock(&self.named) = named;
    }

    /// How many blobs a host holds.
    pub fn count(&self, host: &str) -> usize {
        lock(&self.blobs).get(host).map_or(0, BTreeMap::len)
    }
}

#[async_trait]
impl BlobHosts for MemHosts {
    async fn put(&self, signer: &Keys, host: &str, sha256: &str, bytes: &[u8]) -> Result<()> {
        self.put_keyed(signer, None, host, sha256, bytes).await
    }

    async fn put_typed_keyed(&self, signer: &Keys, key: Option<&str>, host: &str, sha256: &str, bytes: &[u8], content_type: &str) -> Result<()> {
        self.put_keyed(signer, key, host, sha256, bytes).await?;
        lock(&self.types).insert((host.to_string(), sha256.to_string()), content_type.to_string());
        Ok(())
    }

    async fn gate(&self, host: &str) -> Option<crate::upload_keys::Gate> {
        if lock(&self.down).contains(host) {
            return None;
        }
        Some(match lock(&self.kit).get(host) {
            Some((_, scoped)) => crate::upload_keys::Gate::Key { scoped: *scoped },
            None => crate::upload_keys::Gate::Open,
        })
    }

    async fn revoke(&self, app_key: &str, host: &str, label: &str, pubkey: &str) -> Result<()> {
        match lock(&self.kit).get(host).cloned() {
            Some((app, true)) if app == app_key => {
                let now = lock(&self.clock).as_ref().map_or(T0, |c| c.now());
                lock(&self.revoked).insert((host.to_string(), label.to_string(), pubkey.to_string()), now);
                Ok(())
            }
            Some((app, _)) if app != app_key => Err(MessengerError::Transport("err.auth_failed: http 401".into())),
            _ => Ok(()),
        }
    }

    async fn put_keyed(&self, signer: &Keys, key: Option<&str>, host: &str, sha256: &str, bytes: &[u8]) -> Result<()> {
        if lock(&self.down).contains(host) {
            return Err(MessengerError::Transport(format!("err.network: {host} is down")));
        }
        if !self.passes(signer, key, host) {
            return Err(MessengerError::Transport("err.auth_failed: nginx 401".into()));
        }
        if lock(&self.refusing).contains(host) {
            return Err(MessengerError::Transport("err.auth_failed: blossom 403: no_account".into()));
        }
        lock(&self.signers).push((host.to_string(), signer.public_key().to_hex()));
        let delay = *lock(&self.put_delay);
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let gate = lock(&self.hang).clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        {
            let mut left = lock(&self.refuse_after);
            if let Some(left) = left.as_mut() {
                if *left == 0 {
                    return Err(MessengerError::Transport("err.auth_failed: blossom 403: plan_limit".into()));
                }
                *left -= 1;
            }
        }
        {
            let mut budget = lock(&self.budget);
            if let Some(left) = budget.as_mut() {
                if *left == 0 {
                    return Err(MessengerError::Transport("err.network: crashed".into()));
                }
                *left -= 1;
            }
        }
        if crate::blobs::sha256_hex(bytes) != sha256 {
            return Err(MessengerError::Invalid("hash".into()));
        }
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.put_bytes.fetch_add(bytes.len(), Ordering::SeqCst);
        let keep = lock(&self.keep).clone();
        if keep.is_none_or(|k| k(bytes)) {
            lock(&self.blobs).entry(host.to_string()).or_default().insert(sha256.to_string(), bytes.to_vec());
        }
        Ok(())
    }

    async fn serves_paths(&self, host: &str) -> bool {
        !lock(&self.no_paths).contains(host)
    }

    async fn put_at(&self, signer: &Keys, key: Option<&str>, host: &str, path: &str, sha256: &str, bytes: &[u8]) -> Result<()> {
        if !self.serves_paths(host).await {
            return Err(MessengerError::Transport(format!("err.unsupported: {host} {}", crate::blobs::NO_PATHS)));
        }
        self.put_keyed(signer, key, host, sha256, bytes).await?;
        let before = lock(&self.paths).entry(host.to_string()).or_default().insert(path.to_string(), sha256.to_string());
        let mut named = lock(&self.named);
        let named = named.entry(host.to_string()).or_default();
        if let Some(old) = before {
            if let Some(p) = named.get_mut(&old) {
                p.remove(path);
            }
        }
        named.entry(sha256.to_string()).or_default().insert(path.to_string());
        Ok(())
    }

    async fn get_at(&self, host: &str, path: &str) -> Result<Option<Vec<u8>>> {
        if !self.serves_paths(host).await {
            return Ok(None);
        }
        match self.at_path(host, path) {
            Some(sha) => self.get(host, &sha).await,
            None => {
                self.gets.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        }
    }

    async fn get(&self, host: &str, sha256: &str) -> Result<Option<Vec<u8>>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        let gate = lock(&self.get_gate).clone();
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
        if lock(&self.down).contains(host) {
            return Err(MessengerError::Transport(format!("err.network: {host} is down")));
        }
        let found = lock(&self.blobs).get(host).and_then(|b| b.get(sha256).cloned());
        self.get_bytes.fetch_add(found.as_ref().map_or(0, Vec::len), Ordering::SeqCst);
        Ok(found)
    }

    async fn delete(&self, signer: &Keys, host: &str, sha256: &str) -> Result<()> {
        self.delete_keyed(signer, None, host, sha256).await
    }

    async fn delete_keyed(&self, signer: &Keys, key: Option<&str>, host: &str, sha256: &str) -> Result<()> {
        if lock(&self.down).contains(host) {
            return Err(MessengerError::Transport(format!("err.network: {host} is down")));
        }
        if !self.passes(signer, key, host) {
            return Err(MessengerError::Transport("err.auth_failed: nginx 401".into()));
        }
        self.deletes.fetch_add(1, Ordering::SeqCst);
        if let Some(b) = lock(&self.blobs).get_mut(host) {
            b.remove(sha256);
        }
        let gone = lock(&self.named).get_mut(host).and_then(|n| n.remove(sha256)).unwrap_or_default();
        if let Some(p) = lock(&self.paths).get_mut(host) {
            for path in gone {
                p.remove(&path);
            }
        }
        Ok(())
    }
}

/// The post-quantum records of the people of a test, as the relays would
/// hold them (kind 10390): what every device's keyring knows of the others.
/// Empty by default: every note goes under NIP-44, as before the plan.
#[derive(Default)]
pub struct PqRecords(Mutex<HashMap<String, crate::notes::KemPublicKey>>);

/// The keyring of one device of a test (`messenger_giftwrap::PqKeyring`),
/// as the messenger lends its own: the records of the world, the keys this
/// device holds, and a failure on demand.
pub struct TestKeyring {
    records: Arc<PqRecords>,
    held: Mutex<Option<Arc<crate::notes::Held>>>,
    /// Every answer of `seal_key` an error (a directory that does not read).
    pub fail: std::sync::atomic::AtomicBool,
    /// The relays give no whole answer about key records: there is no
    /// word that somebody without a record has none
    /// (`PqKeyring::seal_key_by_word` then refuses).
    pub wordless: std::sync::atomic::AtomicBool,
    /// How many keys were asked for, and how many of them might wait.
    pub asked: AtomicUsize,
    pub waited: AtomicUsize,
}

impl TestKeyring {
    /// The keys this device opens with from now on.
    pub fn set_held(&self, held: Option<crate::notes::Held>) {
        *lock(&self.held) = held.map(Arc::new);
    }
}

impl crate::notes::PqKeyring for TestKeyring {
    fn seal_key<'a>(&'a self, whom: &'a nostr::key::PublicKey, wait: bool) -> messenger_giftwrap::KeyFuture<'a> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::SeqCst);
            if wait {
                self.waited.fetch_add(1, Ordering::SeqCst);
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(messenger_giftwrap::SealError::Failed("the directory does not read".into()));
            }
            Ok(lock(&self.records.0).get(&whom.to_hex()).cloned())
        })
    }

    fn seal_key_by_word<'a>(&'a self, whom: &'a nostr::key::PublicKey) -> messenger_giftwrap::KeyFuture<'a> {
        Box::pin(async move {
            match self.seal_key(whom, true).await? {
                // As the runtime's keyring: silence is not «no record».
                None if self.wordless.load(Ordering::SeqCst) => Err(messenger_giftwrap::SealError::NoWord(crate::notes::PEER_KEY_UNKNOWN.into())),
                key => Ok(key),
            }
        })
    }

    fn held(&self) -> Option<Arc<crate::notes::Held>> {
        lock(&self.held).clone()
    }
}

/// The post-quantum key of the account secret `[byte; 32]`.
#[cfg(test)]
pub fn pq_secret(byte: u8) -> crate::notes::KemSecret {
    veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
}

/// The world of a test: one relay, one set of hosts, one clock.
pub struct World {
    pub relay: Arc<Relay>,
    pub hosts: Arc<MemHosts>,
    pub clock: Arc<FakeClock>,
    /// The post-quantum records of its people.
    pub pq: Arc<PqRecords>,
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    pub fn new() -> Self {
        let (hosts, clock) = (MemHosts::new(), FakeClock::new());
        *lock(&hosts.clock) = Some(clock.clone());
        Self { relay: Relay::new(), hosts, clock, pq: Arc::default() }
    }

    /// The person of `node` turns the post-quantum protection on with the
    /// secret `[byte; 32]`: the record published, and `node` holds it (a
    /// second device of the person holds nothing until
    /// [`Node::pq_install`]).
    #[cfg(test)]
    pub fn pq_on(&self, node: &Node, byte: u8) {
        let kem = pq_secret(byte);
        lock(&self.pq.0).insert(node.me.as_hex().to_string(), kem.public_key().clone());
        node.pq.set_held(Some(crate::notes::Held::new(kem, 1)));
    }

    /// A device of a new person.
    pub async fn node(&self) -> Node {
        self.device(Keys::generate()).await
    }

    /// A device of the person of `keys` (a second device of somebody).
    pub async fn device(&self, keys: Keys) -> Node {
        let db = Db::open_in_memory().await.unwrap_or_else(|e| panic!("db: {e}"));
        self.device_on(keys, db)
    }

    /// A device of the person of `keys` on a database of the caller's (a
    /// file, for the bench).
    pub fn device_on(&self, keys: Keys, db: Db) -> Node {
        self.device_with(keys, db, Arc::new(MemSecrets::default()))
    }

    /// A device on a database and a secret store of the caller's (the
    /// bench saves and loads both).
    pub fn device_with(&self, keys: Keys, db: Db, secrets: Arc<MemSecrets>) -> Node {
        let me = PubKey::parse(&keys.public_key().to_hex()).unwrap_or_else(|| unreachable!("a generated key parses"));
        let net = Arc::new(Net {
            relay: self.relay.clone(),
            me: me.clone(),
            sent: AtomicUsize::new(0),
            subscribed: Mutex::new(Vec::new()),
            syncs: Mutex::new(Vec::new()),
            hints: Mutex::new(Vec::new()),
            synced: Mutex::new(Vec::new()),
            wraps: AtomicUsize::new(0),
            wrap_bytes: AtomicUsize::new(0),
            wrap_max: AtomicUsize::new(0),
            scoped: AtomicUsize::new(0),
            scoped_bytes: AtomicUsize::new(0),
        });
        // No automatic attempts of a file: a failure is told at once.
        let svc = ChannelService::new(db, secrets.clone(), net.clone(), self.hosts.clone(), self.clock.clone()).with_retry_delays(Vec::new());
        // A marker of `settle` comes behind what a Sync brought, as the
        // module's loop reads its stream.
        let sink_net = net.clone();
        svc.set_settle_sink(Some(Arc::new(move |m| {
            lock(&sink_net.synced).push(m);
            true
        })));
        svc.set_signer(Some(keys.clone()));
        let pq = Arc::new(TestKeyring { records: self.pq.clone(), held: Mutex::new(None), fail: Default::default(), wordless: Default::default(), asked: AtomicUsize::new(0), waited: AtomicUsize::new(0) });
        let lent: Arc<dyn crate::notes::PqKeyring> = pq.clone();
        svc.set_pq(Some(lent));
        Node { keys, me, svc, net, secrets, pq, events_seen: Mutex::new(0), inbox_seen: Mutex::new(HashMap::new()), hold: Mutex::new(BTreeSet::new()), held: Mutex::new(Vec::new()), errors: Mutex::new(Vec::new()), wake_at: Mutex::new(None) }
    }

    /// Pumps until nothing new arrives or goes out anywhere.
    pub async fn pump(&self, nodes: &[&Node]) {
        for _ in 0..30 {
            let mut any = false;
            for n in nodes {
                any |= n.sync().await;
            }
            if !any {
                return;
            }
        }
    }
}

/// One device: its key, its service, what it has taken of the relay.
pub struct Node {
    pub keys: Keys,
    pub me: PubKey,
    pub svc: ChannelService,
    pub net: Arc<Net>,
    pub secrets: Arc<MemSecrets>,
    /// The keyring the messenger of this device lends.
    pub pq: Arc<TestKeyring>,
    events_seen: Mutex<usize>,
    inbox_seen: Mutex<HashMap<String, usize>>,
    /// Kinds this device does not hear for now (kept for `release`).
    hold: Mutex<BTreeSet<u16>>,
    held: Mutex<Vec<serde_json::Value>>,
    pub errors: Mutex<Vec<String>>,
    /// When the keepers' turn is due, as the last one and the outcomes
    /// asked (the loop's `wake_at`).
    wake_at: Mutex<Option<u64>>,
}

impl Node {
    /// Stops (`true`) or resumes hearing events of a kind; resumed, what
    /// was held is heard at the next pump.
    pub fn hold(&self, kind: u16, on: bool) {
        let mut h = lock(&self.hold);
        if on {
            h.insert(kind);
        } else {
            h.remove(&kind);
        }
    }

    /// Skips everything on the relay so far (a device offline).
    pub fn skip_all(&self, relay: &Relay) {
        *lock(&self.events_seen) = lock(&relay.events).len();
    }

    /// Skips every gift wrap on the relay so far (a device that was off
    /// while they came: only a catch-up brings them).
    pub fn skip_inboxes(&self, relay: &Relay) {
        let lens: Vec<(String, usize)> = lock(&relay.inbox).iter().map(|(k, v)| (k.clone(), v.len())).collect();
        lock(&self.inbox_seen).extend(lens);
    }

    /// Hears every gift wrap again from the first (the relays hand the
    /// notes of the week again at every start).
    pub fn replay_inboxes(&self) {
        lock(&self.inbox_seen).clear();
    }

    /// The secret `[byte; 32]` comes to this device (confirmed by another
    /// one), and the notes that waited for it are taken, as the module's
    /// loop takes them (`ChannelService::sealed_due`): how many were due.
    #[cfg(test)]
    pub async fn pq_install(&self, byte: u8) -> usize {
        self.pq.set_held(Some(crate::notes::Held::new(pq_secret(byte), 1)));
        let due = self.svc.sealed_due().await.unwrap_or_else(|e| panic!("sealed: {e}"));
        for w in &due {
            match self.svc.on_wrap_heard(&self.keys, w, false).await {
                Ok(out) => self.wake(out.and_then(|o| o.wake)),
                Err(e) => self.note_err(e),
            }
        }
        due.len()
    }

    /// The gift wraps to `who` not heard yet, taken in; how many came.
    pub async fn hear_inbox(&self, who: &str) -> usize {
        let wraps: Vec<serde_json::Value> = {
            let mut seen = lock(&self.inbox_seen);
            let at = seen.entry(who.to_string()).or_insert(0);
            let all = lock(&self.net.relay.inbox);
            let list = all.get(who).cloned().unwrap_or_default();
            let out = list[(*at).min(list.len())..].to_vec();
            *at = list.len();
            out
        };
        for w in &wraps {
            match self.svc.on_wrap(&self.keys, w).await {
                Ok(out) => self.wake(out.and_then(|o| o.wake)),
                Err(e) => self.note_err(e),
            }
        }
        wraps.len()
    }

    fn note_err(&self, e: MessengerError) {
        lock(&self.errors).push(e.to_string());
    }

    /// A turn of the keepers is due: a command asked for one, an outcome
    /// did, or the last one's time came.
    fn turn_due(&self, now: u64) -> bool {
        self.svc.take_turn_asked() || lock(&self.wake_at).is_some_and(|w| w <= now)
    }

    fn wake(&self, at: Option<u64>) {
        if let Some(at) = at {
            let mut w = lock(&self.wake_at);
            *w = Some(w.map_or(at, |have| have.min(at)));
        }
    }

    /// What the outbox has to send, sent; the keepers' turn once the
    /// operations went (as the worker wakes the loop). `true` when
    /// anything went out.
    async fn flush(&self) -> bool {
        match self.svc.flush_outbox().await {
            Ok(f) => {
                self.wake(f.wake);
                if !f.woke.is_empty() {
                    self.wake(Some(0));
                }
                f.sent > 0
            }
            Err(e) => {
                self.note_err(e);
                false
            }
        }
    }

    /// One pass of the device as the module runs it: the outbox sent,
    /// what came taken in (new events of the relay, in order; events held
    /// before and released; gift wraps to me and to every keeper kept
    /// here), the keepers' turn when due, what it left to send sent.
    /// `true` when anything came or went out.
    pub async fn sync(&self) -> bool {
        let relay = &self.net.relay;
        let mut any = self.flush().await;
        let held: Vec<serde_json::Value> = {
            let hold = lock(&self.hold).clone();
            let mut h = lock(&self.held);
            let (now, keep): (Vec<_>, Vec<_>) = h.drain(..).partition(|e| !hold.contains(&(e["kind"].as_u64().unwrap_or(0) as u16)));
            *h = keep;
            now
        };
        let fresh: Vec<serde_json::Value> = {
            let mut seen = lock(&self.events_seen);
            let all = lock(&relay.events);
            let out = all[*seen..].to_vec();
            *seen = all.len();
            out
        };
        // What a Sync brought: history, not live.
        let synced: Vec<serde_json::Value> = lock(&self.net.synced).drain(..).collect();
        for ev in synced {
            any = true;
            match self.svc.on_event(&self.keys, &ev, false).await {
                Ok(out) => self.wake(out.wake),
                Err(e) => self.note_err(e),
            }
        }
        for ev in held.into_iter().chain(fresh) {
            let kind = ev["kind"].as_u64().unwrap_or(0) as u16;
            if lock(&self.hold).contains(&kind) {
                lock(&self.held).push(ev);
                continue;
            }
            any = true;
            match self.svc.on_event(&self.keys, &ev, true).await {
                Ok(out) => self.wake(out.wake),
                Err(e) => self.note_err(e),
            }
        }
        // My inbox, and a keeper's own only where its journal names that
        // key as the inbox (before `inbox`, wire §3): a relay with vguard
        // serves a `#p` only to the connection signed in as it.
        let mut inboxes = vec![self.me.as_hex().to_string()];
        if let Ok(kept) = self.svc.kept().await {
            for cid in kept {
                let named = self.svc.log(&cid).await.ok().flatten().and_then(|l| l.state().keeper().map(|k| k.inbox().clone()));
                if let Ok(Some(k)) = self.svc.keeper_pubkey(&cid).await {
                    if named.as_ref() == Some(&k) {
                        inboxes.push(k.as_hex().to_string());
                    }
                }
            }
        }
        for who in inboxes {
            any |= self.hear_inbox(&who).await > 0;
        }
        // What the events wanted of the relays (the page before a full
        // one, the heads a snapshot names) and the fetches of the member's
        // side (an epoch to open, a shard of a snapshot), as the module runs
        // them beside the loop: here one after the other, once the events
        // are taken; what the asks bring is taken by the next call.
        any |= self.svc.run_asks().await > 0;
        any |= self.fetch().await;
        // The keepers' turn when due, as the loop runs it; what it left
        // to send (an issue, an epoch's wake) goes out at once.
        let now = u64::try_from(self.svc.now()).unwrap_or(0);
        if self.turn_due(now) {
            *lock(&self.wake_at) = None;
            match self.svc.turn().await {
                Ok(turned) => {
                    self.wake(turned.wake);
                    // The jobs of the hosts, as the module runs them beside
                    // the loop: here one after the other, before the rest.
                    any |= self.svc.run_jobs(turned.jobs).await > 0;
                    for job in turned.fetches {
                        let out = self.svc.run_fetch(&self.keys, job).await;
                        self.wake(out.wake);
                        any = true;
                    }
                    any |= self.fetch().await;
                    any |= self.svc.run_asks().await > 0;
                }
                Err(e) => self.note_err(e),
            }
            any |= self.flush().await;
        }
        any
    }

    /// Every fetch of the member's side due now, run (`run_fetch`), until
    /// none is; `true` when any ran.
    async fn fetch(&self) -> bool {
        let mut any = false;
        loop {
            let jobs = self.svc.take_fetches();
            if jobs.is_empty() {
                return any;
            }
            for job in jobs {
                let out = self.svc.run_fetch(&self.keys, job).await;
                self.wake(out.wake);
                any = true;
            }
        }
    }

    pub fn errors(&self) -> Vec<String> {
        lock(&self.errors).clone()
    }

    /// What the device took of the relay so far, when its turn is due and
    /// what failed (the bench saves it with the state of a phase).
    pub fn cursor(&self) -> Cursor {
        Cursor {
            events_seen: *lock(&self.events_seen),
            inbox_seen: lock(&self.inbox_seen).clone(),
            wake_at: *lock(&self.wake_at),
            errors: self.errors(),
            held: lock(&self.held).clone(),
        }
    }

    pub fn set_cursor(&self, c: Cursor) {
        *lock(&self.events_seen) = c.events_seen;
        *lock(&self.inbox_seen) = c.inbox_seen;
        *lock(&self.wake_at) = c.wake_at;
        *lock(&self.errors) = c.errors;
        *lock(&self.held) = c.held;
    }
}

/// `Node::cursor`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    pub events_seen: usize,
    pub inbox_seen: HashMap<String, usize>,
    pub wake_at: Option<u64>,
    pub errors: Vec<String>,
    pub held: Vec<serde_json::Value>,
}
