// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The course of a re-creation of the sync vault (internal/cloud-recovery.md
//! 14.3, 14.10), against a folder for the storage of the account, two
//! devices with the sync of their own and a messenger in memory: no
//! network. The devices move to the new vault in their own cycles
//! (`join::follow`), the module vouching for it as in the app.

use super::*;
use crate::fake::MemoryBox;
use crate::vault::tests::{fake_pq, FakePq, Stand, TestSigner, K1, K2, NSEC};
use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use veydan_core::{db, BoxFuture, Directory};
use veydan_recovery::rk;
use veydan_shell::seams::VaultKey;
use veydan_shell::sync_config::{CloudCredentials, Successor, SyncConfig};
use veydan_sync::{LocalDir, RequestSigner, SignFuture};
use veydan_sync_host::{Hooks, Host, Plan, Registry, Step, SyncManager, TableSpec};

/// The tests of this file register the credentials of the process.
pub(crate) static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const LOCK: Schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
const THINGS: Schema =
    Schema { module: "things", steps: &["CREATE TABLE things (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL)"] };
const ROWS: &[&str] = &["password_vault", "setting", "label", "thing"];
const PLAN: Plan = Plan {
    collect: &[Step::rows("rows", None, "app", ROWS)],
    apply: &[Step::rows("rows", None, "app", ROWS)],
    late: &[],
};

fn things(registry: &mut Registry) {
    registry.table(TableSpec::plain("thing", "things", &["name"]), Hooks::default());
}

struct NoStates;

impl veydan_sync_host::States for NoStates {
    fn state(&self, _: TypeId) -> Option<&(dyn Any + Send + Sync)> {
        None
    }
}

struct Signs;

impl RequestSigner for Signs {
    fn authorization<'a>(&'a self, _: &'a str, _: &'a str, _: Option<[u8; 32]>, _: u64) -> SignFuture<'a> {
        Box::pin(async { Ok("Nostr e30=".to_string()) })
    }
}

/// The module `cloud` as the cycles of sync meet it: it vouches for a
/// successor by [`vault::successor`], with the secret of the account.
struct Module {
    pq: FakePq,
}

impl CloudCredentials for Module {
    fn signer(&self) -> Arc<dyn RequestSigner> {
        Arc::new(Signs)
    }
    fn refresh_hosts(&self) -> BoxFuture<'_, CmdResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn passphrase(&self) -> BoxFuture<'_, CmdResult<Zeroizing<String>>> {
        Box::pin(async { Ok(rk::sync_vault_passphrase(&NSEC)) })
    }
    fn successor<'a>(
        &'a self,
        storage: &'a dyn Storage,
        manifest: &'a Manifest,
        from: &'a str,
    ) -> BoxFuture<'a, CmdResult<Successor>> {
        Box::pin(async move {
            // `successor` reads neither the data file nor anything of it.
            let dir = tempfile::tempdir().map_err(AppError::other)?;
            let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA])
                .await
                .map_err(|e| AppError::other(format!("{e:?}")))?;
            let sources = Sources { db: &pool, signer: &TestSigner, pq: Some(&self.pq) };
            vault::successor(&sources, storage, manifest, from).await
        })
    }
}

/// Called before a request of the storage is signed, with its method and
/// its key: a test changes the identity of the device there.
type Before = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// The storage of Veydan Cloud as a course meets it: every request is
/// signed first — by the very signer the app gives the storage of a course
/// (`sync::IdentityRequests::of_account` over the identity of the device)
/// — and served from the folder of the account whose key signed it: the
/// storage follows the signer, request by request, as the server does. A
/// write meets a wall of the plan when the test says so.
struct Walled {
    signs: Arc<dyn RequestSigner>,
    /// The folder of each account, by its public key.
    roots: Arc<Mutex<BTreeMap<String, PathBuf>>>,
    wall: Arc<Mutex<Option<&'static str>>>,
    before: Arc<Mutex<Option<Before>>>,
}

impl Walled {
    fn check(&self) -> veydan_sync::Result<()> {
        match *self.wall.lock().unwrap() {
            Some("quota") => Err(SyncError::Quota { pool: "files".into(), used: 10, limit: 10 }),
            Some(word) => Err(SyncError::Storage(format!("403: {word} until 1"))),
            None => Ok(()),
        }
    }

    /// Signs the request and gives the folder of the account that signed.
    async fn signed(&self, method: &str, key: &str) -> veydan_sync::Result<LocalDir> {
        use base64::Engine as _;
        let before = self.before.lock().unwrap().clone();
        if let Some(before) = before {
            before(method, key);
        }
        let url = format!("https://vault.test/v1/o/{key}");
        let auth = self.signs.authorization(method, &url, None, 1).await?;
        let json = base64::engine::general_purpose::STANDARD
            .decode(auth.trim_start_matches("Nostr "))
            .map_err(|e| SyncError::Auth(e.to_string()))?;
        let event: veydan_shell::seams::WireEvent = serde_json::from_slice(&json)?;
        match self.roots.lock().unwrap().get(&event.pubkey) {
            Some(root) => Ok(LocalDir::new(root)),
            None => Err(SyncError::Auth(format!("{method}: 403 no_account"))),
        }
    }
}

#[async_trait::async_trait]
impl Storage for Walled {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.signed("GET", prefix).await?.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.signed("GET", key).await?.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        let folder = self.signed("PUT", key).await?;
        self.check()?;
        folder.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        let folder = self.signed("DELETE", key).await?;
        // The connection cut in the middle of a deletion (RE-2).
        if *self.wall.lock().unwrap() == Some("cut") {
            return Err(SyncError::Storage("the connection was cut".into()));
        }
        folder.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.signed("HEAD", key).await?.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        let folder = self.signed("PUT", key).await?;
        self.check()?;
        folder.put_if_absent(key, data).await
    }
}

/// The identity of a device, which the person may replace by the key of
/// another account on the same data file (fifteenth review, L2-1):
/// [`TestSigner`] until `other` is set, then another public key. It signs
/// as the identity of the messenger does: `locked` — the lock is closed,
/// the public key is still told (a row of the data file) and nothing is
/// signed; `absent` — the key was deleted, there is no identity;
/// `refuses` — a code of the seams every signature is refused with.
#[derive(Clone, Default)]
struct Who {
    other: Arc<AtomicBool>,
    locked: Arc<AtomicBool>,
    absent: Arc<AtomicBool>,
    refuses: Arc<Mutex<Option<&'static str>>>,
}

/// The public key of the other account.
fn other_npub() -> String {
    "bb".repeat(32)
}

impl Who {
    fn refusal(&self, signing: bool) -> Option<CloudError> {
        if self.absent.load(Ordering::SeqCst) {
            return Some(CloudError::new(code::NO_IDENTITY, "no identity on this device"));
        }
        if let Some(word) = self.refuses.lock().unwrap().filter(|_| signing) {
            return Some(CloudError::new(word, "the messenger refused to sign"));
        }
        (signing && self.locked.load(Ordering::SeqCst)).then(|| CloudError::new(code::LOCKED, "the lock is closed"))
    }
}

impl Signer for Who {
    fn pubkey(&self) -> veydan_shell::seams::SeamFuture<'_, String> {
        if let Some(refusal) = self.refusal(false) {
            return Box::pin(async move { Err(refusal) });
        }
        match self.other.load(Ordering::SeqCst) {
            true => Box::pin(async { Ok(other_npub()) }),
            false => TestSigner.pubkey(),
        }
    }
    fn nip98<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload: Option<[u8; 32]>,
    ) -> veydan_shell::seams::SeamFuture<'a, veydan_shell::seams::WireEvent> {
        self.nip98_at(method, url, payload, 1)
    }
    /// An event of the key that is the identity at this very call; its
    /// signature is not made: the storage of the tests reads the key.
    fn nip98_at<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        _: Option<[u8; 32]>,
        created_at: u64,
    ) -> veydan_shell::seams::SeamFuture<'a, veydan_shell::seams::WireEvent> {
        Box::pin(async move {
            if let Some(refusal) = self.refusal(true) {
                return Err(refusal);
            }
            Ok(veydan_shell::seams::WireEvent {
                id: String::new(),
                pubkey: self.pubkey().await?,
                created_at,
                kind: 27235,
                tags: vec![vec!["u".into(), url.into()], vec!["method".into(), method.into()]],
                content: String::new(),
                sig: String::new(),
            })
        })
    }
    fn nip44_encrypt<'a>(&'a self, to: &'a str, plaintext: &'a [u8]) -> veydan_shell::seams::SeamFuture<'a, Vec<u8>> {
        TestSigner.nip44_encrypt(to, plaintext)
    }
    fn nip44_decrypt<'a>(
        &'a self,
        from: &'a str,
        payload: &'a [u8],
    ) -> veydan_shell::seams::SeamFuture<'a, Zeroizing<Vec<u8>>> {
        TestSigner.nip44_decrypt(from, payload)
    }
    fn export_for_escrow(&self) -> veydan_shell::seams::SeamFuture<'_, Zeroizing<[u8; 32]>> {
        TestSigner.export_for_escrow()
    }
    fn derive_secret<'a>(&'a self, label: &'a str) -> veydan_shell::seams::SeamFuture<'a, Zeroizing<[u8; 32]>> {
        TestSigner.derive_secret(label)
    }
}

/// One device of the account: its data file with the tables of sync and
/// of the course, its sync on the folder of the account, its messenger,
/// the box `cloud` of its lock.
struct Device {
    core: Core,
    sync: SyncManager,
    pq: FakePq,
    boxed: MemoryBox,
    who: Who,
    _dir: tempfile::TempDir,
}

impl Device {
    async fn new(folder: &Path) -> Device {
        Device::of(folder, true).await
    }

    /// A device of a product without the module of the things (Chat beside
    /// Space): `thing` is no kind of its registry.
    async fn without_things(folder: &Path) -> Device {
        Device::of(folder, false).await
    }

    async fn of(folder: &Path, with_things: bool) -> Device {
        let dir = tempfile::tempdir().unwrap();
        let schemas = [veydan_core::SCHEMA, LOCK, veydan_sync_host::SCHEMA, SCHEMA, THINGS];
        let pool = db::open(&dir.path().join(db::DB_FILE), &schemas).await.unwrap();
        let mut registry = Registry::new();
        if with_things {
            registry.add("things", things);
        }
        let registry = registry.finish(&PLAN).unwrap();
        let core = Core::new(pool, dir.path().to_owned(), Directory::default());
        let cfg = SyncConfig {
            enabled: true,
            backend: "folder".into(),
            folder_path: folder.to_string_lossy().into_owned(),
            ..SyncConfig::default()
        };
        config::save_config(&core.db, &cfg).await.unwrap();
        let sync = SyncManager::new(registry);
        sync.mark_ready();
        let who = Who::default();
        Device { core, sync, pq: fake_pq(Stand::Secret(1, K1)), boxed: MemoryBox::default(), who, _dir: dir }
    }

    fn db(&self) -> &Pool<Sqlite> {
        &self.core.db
    }

    fn sources(&self) -> Sources<'_> {
        Sources { db: &self.core.db, signer: &self.who, pq: Some(&self.pq) }
    }

    async fn cycle(&self) -> CmdResult<Vec<String>> {
        veydan_sync_host::cycle(Host::States(&NoStates), &self.core, &self.sync).await
    }

    /// Two cycles: what the first applied or held back, the second sends.
    async fn sync(&self) {
        self.cycle().await.unwrap();
        self.cycle().await.unwrap();
    }

    async fn run(&self, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_string())).execute(self.db()).await.unwrap();
    }

    async fn things(&self) -> Vec<(String, String)> {
        sqlx::query_as("SELECT id, name FROM things ORDER BY id").fetch_all(self.db()).await.unwrap()
    }

    async fn bound(&self) -> String {
        config::load_binding(self.db()).await.unwrap().vault_id
    }

    /// The backend the module sees: `cloud` while the course or the
    /// settle runs, the folder of the account for the cycles of sync
    /// (one setting says both; the storage of `cloud` is a server).
    async fn on(&self, backend: &str) {
        settings::set(self.db(), "sync_backend", backend).await.unwrap();
    }

    async fn course(&self) -> Option<Course> {
        load(self.db()).await.unwrap()
    }
}

/// The account: a vault made by `a` as a holder at the root of a folder,
/// four things on it, `b` bound too.
struct World {
    folder: tempfile::TempDir,
    a: Device,
    b: Device,
    old: String,
    wall: Arc<Mutex<Option<&'static str>>>,
    /// The storage of each account by its public key: the folder of the
    /// account of the devices, and that of the other account once the
    /// identity of `a` is switched to it. The storage follows the signer.
    roots: Arc<Mutex<BTreeMap<String, PathBuf>>>,
    /// What a test does before a request of the storage is signed.
    before: Arc<Mutex<Option<Before>>>,
}

fn ready() -> Server {
    Server {
        layout: 2,
        state: AccountState::Free,
        pools: vec![("text".into(), 10, 100), ("files".into(), 40, 100)],
        total: None,
        as_of: 0,
    }
}

fn every_kind(_: &str) -> bool {
    true
}

impl World {
    async fn new() -> World {
        let folder = tempfile::tempdir().unwrap();
        config::register_sync_cloud_credentials(Arc::new(Module { pq: fake_pq(Stand::Secret(1, K1)) }));
        let (a, b) = (Device::new(folder.path()).await, Device::new(folder.path()).await);
        let make = vault::new_vault(&a.sources()).await.unwrap();
        let device = config::device_id(a.db()).await.unwrap();
        let (engine, vmk) = Engine::create_with(Box::new(LocalDir::new(folder.path())), &device, make).await.unwrap();
        let old = engine.vault_id().to_string();
        for d in [&a, &b] {
            veydan_sync_host::join::bind(d.db(), d.sync.registry(), &old, &vmk).await.unwrap();
        }
        let roots = BTreeMap::from([(TestSigner.pubkey().await.unwrap(), folder.path().to_path_buf())]);
        let w = World {
            folder,
            a,
            b,
            old,
            wall: Arc::default(),
            roots: Arc::new(Mutex::new(roots)),
            before: Arc::default(),
        };
        // The origin `born`, sealed by the holder.
        let status = w.settle(&w.a).await;
        assert!(status.closed, "{status:?}");
        for n in 1..=4 {
            w.a.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
        }
        w.a.sync().await;
        w.b.sync().await;
        assert_eq!(w.b.things().await.len(), 4);
        w
    }

    fn root(&self) -> PathBuf {
        self.folder.path().to_path_buf()
    }

    /// The storage the app gives a course of the device `d`: it signs
    /// only as the account asked for, with the identity of `d`
    /// (`sync::storage_of_account` builds the same signer over the seam).
    fn opener(&self, d: &Device) -> impl Fn(&str) -> CmdResult<Box<dyn Storage>> + Send + Sync + 'static {
        let (who, roots, wall, before) = (d.who.clone(), self.roots.clone(), self.wall.clone(), self.before.clone());
        move |npub: &str| {
            let who: Arc<dyn Signer> = Arc::new(who.clone());
            let signs = Arc::new(crate::sync::IdentityRequests::of_account(Some(who), npub));
            Ok(Box::new(Walled { signs, roots: roots.clone(), wall: wall.clone(), before: before.clone() })
                as Box<dyn Storage>)
        }
    }

    /// The person deletes the identity of `a` and imports the key of
    /// another account on the same data file: the binding and the course
    /// stay, and the storage of Veydan Cloud is now that account's, with a
    /// vault of its own in its root (fifteenth review, L2-1).
    async fn switch_identity(&self, root: &Path) {
        Engine::create(Box::new(LocalDir::new(root)), "the passphrase of the other account", "device-x")
            .await
            .unwrap();
        self.roots.lock().unwrap().insert(other_npub(), root.to_path_buf());
        self.a.who.other.store(true, Ordering::SeqCst);
    }

    async fn start(&self, d: &Device, halt: Option<&(dyn Fn(Halt) -> bool + Send + Sync)>) -> CmdResult<MoveStatus> {
        self.start_on(d, &ready(), &every_kind, halt).await
    }

    async fn start_on(
        &self,
        d: &Device,
        server: &Server,
        known: &(dyn Fn(&str) -> bool + Send + Sync),
        halt: Option<&(dyn Fn(Halt) -> bool + Send + Sync)>,
    ) -> CmdResult<MoveStatus> {
        let sources = d.sources();
        let open = self.opener(d);
        let g = Ground { sources: &sources, boxed: &d.boxed, open: &open, halt, escrow: None, store: None, refresh: None };
        d.on(config::CLOUD_BACKEND).await;
        let out = start(&g, server, known).await;
        d.on("folder").await;
        out
    }

    async fn advance(&self, d: &Device, halt: Option<&(dyn Fn(Halt) -> bool + Send + Sync)>) -> CmdResult<MoveStatus> {
        let sources = d.sources();
        let open = self.opener(d);
        let g = Ground { sources: &sources, boxed: &d.boxed, open: &open, halt, escrow: None, store: None, refresh: None };
        d.on(config::CLOUD_BACKEND).await;
        let out = advance(&g).await;
        d.on("folder").await;
        out
    }

    /// [`Self::advance`] with the client of Veydan Cloud and the store of
    /// the escrows over the server `fake`, which tell whether the account
    /// has an escrow of the twelve words — as `with_ground` of the app
    /// gives them.
    async fn advance_escrow(&self, d: &Device, fake: &crate::fake::Fake) -> CmdResult<MoveStatus> {
        self.advance_over(d, fake, None).await
    }

    /// [`Self::advance_escrow`] with the refresh of the escrow of `d`.
    async fn advance_refreshing(&self, d: &Device, fake: &crate::fake::Fake, refresh: &dyn Refresh) -> CmdResult<MoveStatus> {
        self.advance_over(d, fake, Some(refresh)).await
    }

    async fn advance_over(
        &self,
        d: &Device,
        fake: &crate::fake::Fake,
        refresh: Option<&dyn Refresh>,
    ) -> CmdResult<MoveStatus> {
        let sources = d.sources();
        let open = self.opener(d);
        let api = fake.client();
        let hosts = fake.vault_hosts();
        // The account of the fake server is the one its signer names.
        let store = move |_npub: &str| -> Box<dyn crate::escrow::EscrowStore> {
            Box::new(crate::escrow::HttpEscrowStore::new(hosts.clone(), Arc::new(crate::fake::FixedSigner)))
        };
        let g = Ground {
            sources: &sources,
            boxed: &d.boxed,
            open: &open,
            halt: None,
            escrow: Some(&api),
            store: Some(&store),
            refresh,
        };
        d.on(config::CLOUD_BACKEND).await;
        let out = advance(&g).await;
        d.on("folder").await;
        out
    }

    /// A pass of a device with no course of its own over the old vault of
    /// the vault it is bound to, as at `now` (RE-2).
    async fn take_over(&self, d: &Device, now: u64) -> CmdResult<bool> {
        let sources = d.sources();
        let open = self.opener(d);
        let g = Ground { sources: &sources, boxed: &d.boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
        d.on(config::CLOUD_BACKEND).await;
        let out = take_over_at(&g, now).await;
        d.on("folder").await;
        out
    }

    /// The vault `d` is bound to, read from the folder with the key of `d`.
    async fn bound_engine(&self, d: &Device) -> Engine {
        let binding = config::load_binding(d.db()).await.unwrap();
        let vmk = Vmk::from_base64(&binding.vmk_b64).unwrap();
        let root = config::load_root(d.db()).await;
        let storage = config::rooted(Box::new(LocalDir::new(self.folder.path())), &root).unwrap();
        Engine::with_key(storage, &vmk, &binding.vault_id, "reader")
    }

    async fn cancel(&self, d: &Device, elsewhere: bool) -> CmdResult<()> {
        let sources = d.sources();
        let open = self.opener(d);
        let g = Ground { sources: &sources, boxed: &d.boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
        d.on(config::CLOUD_BACKEND).await;
        let out = cancel(&g, elsewhere).await;
        d.on("folder").await;
        out
    }

    async fn settle(&self, d: &Device) -> VaultStatus {
        let root = self.root();
        d.on(config::CLOUD_BACKEND).await;
        let out = vault::settle(&d.sources(), || Ok(Box::new(LocalDir::new(&root)) as Box<dyn Storage>)).await;
        d.on("folder").await;
        out.unwrap()
    }

    /// Every object of the folder with its bytes.
    fn objects(&self) -> BTreeMap<String, Vec<u8>> {
        tree(self.folder.path())
    }

    /// The objects of the old vault: the root but its manifest and the
    /// catalogues.
    fn old_objects(&self) -> BTreeMap<String, Vec<u8>> {
        self.objects().into_iter().filter(|(k, _)| k != MANIFEST_KEY && !k.starts_with(CATALOGUE_PREFIX)).collect()
    }

    /// The vault id the manifest of the root names.
    async fn root_names(&self) -> String {
        match Engine::probe(&LocalDir::new(self.folder.path())).await.unwrap() {
            Probe::Vault(m) => m.vault_id,
            other => panic!("{other:?}"),
        }
    }

    /// The catalogues in the root.
    fn catalogues(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .objects()
            .keys()
            .filter_map(|k| k.strip_prefix(CATALOGUE_PREFIX))
            .filter_map(|k| k.split_once('/').map(|(id, _)| id.to_string()))
            .collect();
        out.dedup();
        out
    }

    /// The things of the vault the root points to, read from scratch: the
    /// name of each, none for a tombstone.
    async fn in_the_vault(&self, d: &Device) -> BTreeMap<String, Option<String>> {
        let binding = config::load_binding(d.db()).await.unwrap();
        let vmk = Vmk::from_base64(&binding.vmk_b64).unwrap();
        let root = config::load_root(d.db()).await;
        let storage = config::rooted(Box::new(LocalDir::new(self.folder.path())), &root).unwrap();
        let engine = Engine::with_key(storage, &vmk, &binding.vault_id, "reader");
        let read = engine.read_every_log().await.unwrap();
        assert!(read.broken.is_empty(), "{:?}", read.broken);
        read.ops
            .iter()
            .filter(|op| op.entity_type == "thing")
            .map(|op| (op.entity_id.clone(), (!op.deleted).then(|| op.payload["name"].as_str().unwrap().to_string())))
            .collect()
    }

    /// Steps 6 and 7 on both devices, then step 9 on its day: one vault
    /// is left, the one of the course.
    async fn finish(&self, c: &Course) {
        self.a.sync().await;
        self.b.sync().await;
        self.a.sync().await;
        self.day_of_deletion(&self.a).await;
        let status = self.advance(&self.a, None).await.unwrap();
        assert_eq!(status.stage, "done");
        for d in [&self.a, &self.b] {
            assert_eq!(d.bound().await, c.to_id);
            assert_eq!(config::load_root(d.db()).await, c.catalogue);
        }
        assert_eq!(self.root_names().await, c.catalogue);
        assert_eq!(self.catalogues(), std::slice::from_ref(&c.catalogue), "one vault");
    }

    /// The day of the deletion has come.
    async fn day_of_deletion(&self, d: &Device) {
        sqlx::query("UPDATE cloud_vault_move SET delete_at = 1, tail_at = 0").execute(d.db()).await.unwrap();
    }
}

/// Every object under `root` with its bytes.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let key = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(key, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn word(e: AppError) -> String {
    e.to_string()
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect()
}

fn named(rows: &[(&str, &str)]) -> BTreeMap<String, Option<String>> {
    rows.iter().map(|(id, name)| (id.to_string(), Some(name.to_string()))).collect()
}

/// Every object `before` had is there with the same bytes.
fn whole(before: &BTreeMap<String, Vec<u8>>, now: &BTreeMap<String, Vec<u8>>, at: &str) {
    for (key, bytes) in before {
        assert_eq!(now.get(key), Some(bytes), "{at}: {key} of the old vault changed or went");
    }
}

/// The whole course on its happy road: nothing of the old vault is written
/// or removed until step 9, the root is switched by one write to a pointer
/// that opens with nothing, both devices move and keep what they had not
/// sent, the status tells each stage, and on its day the old vault goes —
/// its objects, never the pointer or the new vault.
#[tokio::test]
async fn a_vault_made_anew_keeps_every_record_and_the_old_one_until_the_last_step() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    settings::set(w.a.db(), LAYOUT_KEY, "2").await.unwrap();
    w.b.run("UPDATE things SET name = 'two, by b' WHERE id = 't-2'").await;
    w.b.sync().await;
    // Not sent before the switch.
    w.a.run("UPDATE things SET name = 'one, by a' WHERE id = 't-1'").await;
    let before = w.old_objects();

    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.clone()), (stage::SWITCHED, None), "{status:?}");
    assert!(status.done > 0 && status.delete_at.is_some(), "{status:?}");
    let course = w.a.course().await.unwrap();
    whole(&before, &w.old_objects(), "after the switch");
    assert_eq!(w.old_objects().len(), before.len(), "nothing was added to the old vault");
    // The root is a pointer: its manifest names the catalogue and opens
    // with neither passphrase.
    assert_eq!(w.root_names().await, course.catalogue);
    let pointer = match Engine::probe(&LocalDir::new(w.root())).await.unwrap() {
        Probe::Vault(m) => m,
        other => panic!("{other:?}"),
    };
    assert!(pointer.unlock(&rk::sync_vault_passphrase(&NSEC)).is_err());
    assert_eq!(w.catalogues(), std::slice::from_ref(&course.catalogue));

    // Step 6 and 7: the devices move in their cycles.
    w.a.sync().await;
    w.b.sync().await;
    w.a.sync().await;
    for d in [&w.a, &w.b] {
        assert_eq!(d.bound().await, course.to_id);
        assert_eq!(config::load_root(d.db()).await, course.catalogue);
    }
    let expected = [("t-1", "one, by a"), ("t-2", "two, by b"), ("t-3", "thing 3"), ("t-4", "thing 4")];
    assert_eq!(w.a.things().await, pairs(&expected));
    assert_eq!(w.b.things().await, pairs(&expected));
    assert_eq!(w.in_the_vault(&w.a).await, named(&expected));
    whole(&before, &w.old_objects(), "after the moves");

    // The new vault is closed: `moved` under the seal of the secret.
    let status = w.settle(&w.a).await;
    assert_eq!(
        (status.vault.as_str(), status.closed, status.old_left, status.server_ready),
        ("v2", true, true, true),
        "{status:?}"
    );
    assert_eq!(status.course.as_ref().map(|m| m.stage.as_str()), Some(stage::SWITCHED));

    // Step 8: a round of the tail; the old vault is kept till its day.
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    whole(&before, &w.old_objects(), "after the tail");

    // Step 9.
    w.day_of_deletion(&w.a).await;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, "done");
    assert!(w.a.course().await.is_none());
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys().collect::<Vec<_>>());
    assert_eq!(w.root_names().await, course.catalogue, "the pointer stays");
    assert_eq!(w.a.boxed.get(KEY_FROM).await.unwrap(), None, "the key of the old vault is gone");
    let status = w.settle(&w.a).await;
    assert!(status.closed && !status.old_left, "{status:?}");
    // The status says the old copy is gone (RE-2), on its date.
    let gone = status.course.clone().expect("told");
    assert_eq!(gone.stage, DELETED, "{status:?}");
    assert!(gone.delete_at.is_some_and(|at| at >= course.started_at), "{status:?}");
    // Everything goes on in the new vault.
    w.b.run("UPDATE things SET name = 'three, by b' WHERE id = 't-3'").await;
    w.b.sync().await;
    w.a.sync().await;
    assert_eq!(w.a.things().await[2], ("t-3".to_string(), "three, by b".to_string()));
}

/// A carry the other device writes into between every round and its check
/// never reads as the old vault: after ten calls in a row the course
/// pauses `not_converging` with what the check found and the way out of a
/// cancel; once the writes stop it switches, and the pause and its reasons
/// are gone (seventh review, F9).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_carry_that_never_converges_pauses_with_its_reasons() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let (n, handle, b) = (std::sync::atomic::AtomicUsize::new(100), tokio::runtime::Handle::current(), &w.b);
    let writing = AtomicBool::new(true);
    let writes = |at: Halt| -> bool {
        if at == Halt::After(3) && writing.load(Ordering::SeqCst) {
            let k = n.fetch_add(1, Ordering::SeqCst);
            tokio::task::block_in_place(|| {
                handle.block_on(async {
                    b.run(&format!("INSERT INTO things (id, name) VALUES ('t-{k}', 'late')")).await;
                    b.sync().await;
                })
            });
        }
        false
    };
    let status = w.start(&w.a, Some(&writes)).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::CARRYING, None), "{status:?}");
    let mut status = status;
    for _ in 1..NOT_CONVERGING_AFTER {
        status = w.advance(&w.a, Some(&writes)).await.unwrap();
    }
    assert_eq!(status.paused.as_deref(), Some(paused::NOT_CONVERGING), "{status:?}");
    assert_eq!(status.way_out.as_deref(), Some(way_out::CANCEL));
    assert!(status.why.as_deref().is_some_and(|why| why.contains("is not in the new vault")), "{status:?}");
    // What the settle shows is the same.
    let shown = w.settle(&w.a).await.course.expect("the course");
    assert_eq!((shown.paused, shown.why), (status.paused.clone(), status.why.clone()));
    writing.store(false, Ordering::SeqCst);
    let status = w.advance(&w.a, Some(&writes)).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused, status.why, status.way_out), (stage::SWITCHED, None, None, None));
}

/// The course dies right after each of its steps and after writes of the
/// carry, and goes on from what its row says: the end is the same, nothing
/// of the old vault changes before step 9, and an edit made on the other
/// device meanwhile is not lost — written to the old vault before the
/// switch, or to the new one after it.
#[tokio::test]
async fn carry_resumes_after_each_step() {
    let _turn = TURN.lock().await;
    let mut points: Vec<Halt> = [1, 2, 3, 4, 5, 8, 9].into_iter().map(Halt::After).collect();
    points.extend([1, 2, 3, 5, 8].into_iter().map(Halt::Write));
    for point in points {
        let w = World::new().await;
        for n in 5..=12 {
            // More files in the logs, so that writes of the carry are many.
            w.b.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
            w.b.sync().await;
        }
        w.a.sync().await;
        let before = w.old_objects();
        let fired = AtomicBool::new(false);
        let halt = |at: Halt| at == point && !fired.swap(true, Ordering::SeqCst);
        // Every call of the course may die at the point; the next goes on.
        let died = |answer: CmdResult<MoveStatus>| match answer {
            Ok(_) => {}
            Err(e) => assert!(word(e).contains("halted"), "{point:?}"),
        };
        died(w.start(&w.a, Some(&halt)).await);
        whole(&before, &w.old_objects(), &format!("{point:?}: right after the start"));

        // While the device is down, the other one writes: to the old vault
        // before the switch, to the new one after it.
        w.b.run("UPDATE things SET name = 'two, by b' WHERE id = 't-2'").await;
        w.b.sync().await;
        for _ in 0..5 {
            if w.a.course().await.is_some_and(|c| c.stage == stage::SWITCHED) {
                break;
            }
            died(w.advance(&w.a, Some(&halt)).await);
            whole(&before, &w.old_objects(), &format!("{point:?}: before the switch"));
        }
        assert_eq!(w.a.course().await.map(|c| c.stage), Some(stage::SWITCHED.to_string()), "{point:?}");
        // Step 6, the tail (step 8), step 7.
        w.a.sync().await;
        died(w.advance(&w.a, Some(&halt)).await);
        w.b.sync().await;
        w.a.sync().await;
        whole(&before, &w.old_objects(), &format!("{point:?}: moved"));
        // Step 9.
        w.day_of_deletion(&w.a).await;
        for _ in 0..3 {
            if w.a.course().await.is_none() {
                break;
            }
            died(w.advance(&w.a, Some(&halt)).await);
        }
        assert!(fired.load(Ordering::SeqCst), "{point:?}: the course never came there");
        assert!(w.a.course().await.is_none(), "{point:?}: the course is over");
        assert!(w.old_objects().is_empty(), "{point:?}: the old vault is gone");
        assert_eq!(w.catalogues().len(), 1, "{point:?}: one vault");
        w.a.sync().await;
        w.b.sync().await;
        let expected = [
            ("t-1", "thing 1"),
            ("t-2", "two, by b"),
            ("t-3", "thing 3"),
            ("t-4", "thing 4"),
            ("t-5", "thing 5"),
            ("t-6", "thing 6"),
            ("t-7", "thing 7"),
            ("t-8", "thing 8"),
            ("t-9", "thing 9"),
            ("t-10", "thing 10"),
            ("t-11", "thing 11"),
            ("t-12", "thing 12"),
        ];
        // The rows as the data file orders them.
        let mut expected = expected;
        expected.sort();
        assert_eq!(w.a.things().await, pairs(&expected), "{point:?}");
        assert_eq!(w.b.things().await, pairs(&expected), "{point:?}");
        assert_eq!(w.in_the_vault(&w.b).await, named(&expected), "{point:?}");
        assert_eq!(w.a.bound().await, w.b.bound().await, "{point:?}");
        assert_ne!(w.a.bound().await, w.old, "{point:?}");
    }
}

/// A second device does not start while a catalogue of another one is in
/// the root; the person cancels that one there and starts here; the
/// creator whose catalogue was cancelled does not switch, takes its
/// remnant away and moves to the vault that won, as every device does.
#[tokio::test]
async fn two_creators_end_with_one_vault() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let before = w.old_objects();
    let halt = |at: Halt| at == Halt::After(2);
    let first = w.start(&w.a, Some(&halt)).await;
    assert!(first.err().map(word).unwrap_or_default().contains("halted"));
    let theirs = w.a.course().await.unwrap();
    assert_eq!(theirs.stage, stage::CARRYING);

    let refused = w.start(&w.b, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::ELSEWHERE), "{refused}");
    assert!(w.b.course().await.is_none());
    let status = w.settle(&w.b).await;
    assert!(status.course.as_ref().is_some_and(|m| m.elsewhere), "{status:?}");

    // «Cancel that one and start here.»
    w.cancel(&w.b, true).await.unwrap();
    assert!(w.catalogues().is_empty());
    let status = w.start(&w.b, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let ours = w.b.course().await.unwrap();
    assert_eq!(w.root_names().await, ours.catalogue);

    // The creator that was cancelled.
    let stopped = w.advance(&w.a, None).await.map_err(word).unwrap_err();
    assert!(stopped.contains(words::CANCELLED) || stopped.contains(words::SUPERSEDED), "{stopped}");
    assert!(w.a.course().await.is_none());
    assert_eq!(w.a.boxed.get(KEY_TO).await.unwrap(), None);
    assert_eq!(w.catalogues(), std::slice::from_ref(&ours.catalogue), "one vault");
    assert_eq!(w.root_names().await, ours.catalogue);
    whole(&before, &w.old_objects(), "two creators");
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.a.bound().await, ours.to_id);
    assert_eq!(w.a.things().await.len(), 4);
}

/// A storage whose first read of the manifest of the root answers what the
/// root held before: the canceller read the root just before the creator
/// switched it (third review, D4).
struct StaleRoot {
    inner: LocalDir,
    stale: Mutex<Option<Vec<u8>>>,
}

#[async_trait::async_trait]
impl Storage for StaleRoot {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        if key == MANIFEST_KEY {
            if let Some(stale) = self.stale.lock().unwrap().take() {
                return Ok(Some(stale));
            }
        }
        self.inner.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        self.inner.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.inner.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        self.inner.put_if_absent(key, data).await
    }
}

/// The interleaving of the third review (D4), the canceller's side: B reads
/// the root, A switches it to its catalogue, B cancels «another device's»
/// re-creation. The catalogue the root now names is not taken away: the
/// live vault stays whole and every device moves to it.
#[tokio::test]
async fn a_cancel_of_another_device_does_not_take_the_vault_the_root_was_switched_to() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let refused = w.start(&w.b, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::ELSEWHERE), "{refused}");
    // What B read of the root, then A switches.
    let read_by_b = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    assert_eq!(w.root_names().await, c.catalogue);
    let switched = w.objects();

    let sources = w.b.sources();
    let root = w.root();
    let stale = Arc::new(Mutex::new(Some(read_by_b)));
    let open = move |_: &str| {
        let stale = stale.lock().unwrap().take();
        Ok(Box::new(StaleRoot { inner: LocalDir::new(&root), stale: Mutex::new(stale) }) as Box<dyn Storage>)
    };
    let g = Ground { sources: &sources, boxed: &w.b.boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
    w.b.on(config::CLOUD_BACKEND).await;
    cancel(&g, true).await.unwrap();
    w.b.on("folder").await;

    assert_eq!(w.root_names().await, c.catalogue);
    assert_eq!(w.objects(), switched, "the vault of the root is whole");
    w.b.sync().await;
    assert_eq!(w.b.bound().await, c.to_id);
    assert_eq!(w.in_the_vault(&w.b).await.len(), 4);
}

/// The interleaving of the third review (D4), the creator's side: the
/// catalogue is taken away by a canceller that read the root before the
/// PUT of the pointer. The creator finds its manifest gone after the PUT,
/// puts the manifest of the root before back and waits; its next step
/// ends the course, and the devices stay in the old vault with every row.
#[tokio::test]
async fn a_creator_whose_catalogue_went_at_the_switch_puts_the_root_back() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let c = w.a.course().await.unwrap();
    let root_before = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    let old = w.old_objects();
    let gone = w.root().join(catalogue_of(&c.catalogue));
    let takes = move |at: Halt| {
        if at == Halt::After(5) {
            std::fs::remove_dir_all(&gone).unwrap();
        }
        false
    };
    let status = w.advance(&w.a, Some(&takes)).await.unwrap();
    assert_eq!(status.paused.as_deref(), Some(paused::ELSEWHERE), "{status:?}");
    assert_eq!(std::fs::read(w.root().join(MANIFEST_KEY)).unwrap(), root_before, "the root names the old vault");
    whole(&old, &w.old_objects(), "a switch taken back");

    let stopped = w.advance(&w.a, None).await.map_err(word).unwrap_err();
    assert!(stopped.contains(words::CANCELLED), "{stopped}");
    assert!(w.a.course().await.is_none());
    for d in [&w.a, &w.b] {
        d.sync().await;
        assert_eq!(d.bound().await, w.old);
        assert_eq!(d.things().await.len(), 4);
    }
}

/// A catalogue of a vault before this one, waiting for step 9 of a course
/// of another device, is no re-creation of another device (third review,
/// D6): a device whose accepted origin names it starts a re-creation, and
/// its cancel of «another device's» takes nothing away.
#[tokio::test]
async fn a_catalogue_of_the_own_line_is_no_course_of_another_device() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.finish(&first).await;
    // B makes the vault anew again and does not reach step 9: the
    // catalogue of the first vault made anew stays in the root.
    let status = w.start(&w.b, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED, "{status:?}");
    let second = w.b.course().await.unwrap();
    assert_eq!(w.catalogues().len(), 2);
    w.b.sync().await;
    assert_eq!(w.b.bound().await, second.to_id);
    // A third device of the vault of now, its origin accepted.
    let c = Device::new(w.folder.path()).await;
    let binding = config::load_binding(w.b.db()).await.unwrap();
    veydan_sync_host::join::bind(c.db(), c.sync.registry(), &binding.vault_id, &Vmk::from_base64(&binding.vmk_b64).unwrap())
        .await
        .unwrap();
    let status = w.settle(&c).await;
    assert!(status.closed, "{status:?}");
    assert_eq!(config::load_root(c.db()).await, second.catalogue);
    // The ancestors of the origin it accepted are behind it (third review,
    // minors).
    assert!(config::load_past(c.db()).await.superseded.contains(&first.to_id));

    let before = w.objects();
    w.cancel(&c, true).await.unwrap();
    assert_eq!(w.objects(), before, "the catalogue of the vault before stays for its step 9");
    let status = w.start(&c, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED, "{status:?}");
}

/// The secret of the account is reset between the switch and the first
/// move (third review, D5): the creator, holding the key of the vault made
/// anew in its box, wraps it under the new generation and seals its origin
/// again, and every device moves to it with every row.
#[tokio::test]
async fn a_reset_after_the_switch_does_not_leave_the_vault_made_anew_closed() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    assert_eq!(c.generation, 1);
    for d in [&w.a, &w.b] {
        d.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    }
    config::register_sync_cloud_credentials(Arc::new(Module { pq: fake_pq(Stand::Secret(2, K2)) }));

    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused), (stage::SWITCHED, None));
    for d in [&w.b, &w.a] {
        d.sync().await;
        assert_eq!(d.bound().await, c.to_id, "the vault made anew opens under the new generation");
        assert_eq!(d.things().await.len(), 4);
    }
    assert_eq!(w.a.course().await.unwrap().generation, 2);
    let status = w.settle(&w.b).await;
    assert!(status.closed && status.generation == 2, "{status:?}");
}

/// The answer of the PUT of the pointer is lost; a device moves to the
/// vault made anew and, after a reset of the secret, wraps its manifest
/// under the new generation (seventh review, F2). The creator, back, finds
/// the bytes of the manifest of `N` changed: that is no catalogue taken
/// away. Before, it put the root before back and, at its next step,
/// removed the catalogue the root named — the live vault went.
#[tokio::test]
async fn a_lost_switch_and_a_rewrapped_vault_made_anew_keep_it() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(5);
    assert!(w.start(&w.a, Some(&halt)).await.is_err(), "the answer of the PUT is lost");
    let c = w.a.course().await.unwrap();
    assert_eq!(c.stage, stage::CARRYING);
    assert_eq!(w.root_names().await, c.catalogue);
    w.b.sync().await;
    assert_eq!(w.b.bound().await, c.to_id);
    // A reset of the secret: B holds generation 2 and keeps 1, and wraps
    // the manifest of `N` under 2.
    let manifest_key = format!("{}/{MANIFEST_KEY}", catalogue_of(&c.catalogue));
    let before = std::fs::read(w.root().join(&manifest_key)).unwrap();
    w.b.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.b.pq.earlier.lock().unwrap().push((1, K1));
    assert!(w.settle(&w.b).await.opens);
    assert_ne!(std::fs::read(w.root().join(&manifest_key)).unwrap(), before, "rewrapped");
    for _ in 0..2 {
        let _ = w.advance(&w.a, None).await;
        assert_eq!(w.root_names().await, c.catalogue, "the root names the vault made anew");
        assert!(w.root().join(&manifest_key).exists(), "the vault made anew is there");
    }
    assert_eq!(w.a.course().await.unwrap().stage, stage::SWITCHED);
    w.b.sync().await;
    assert_eq!(w.in_the_vault(&w.b).await.len(), 4);
}

/// Another device makes `N` anew into `N2` within the stay of `O`, and
/// the creator moves on to `N2` (seventh review, F1): it reached `N` and
/// beyond, so its step 9 deletes `O` on its day. Before, step 9 asked the
/// binding to be `N` and `O` stayed for ever.
#[tokio::test]
async fn step_nine_goes_on_a_creator_that_went_beyond_the_vault_made_anew() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.b.bound().await, first.to_id);
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    assert_eq!(w.a.bound().await, second.to_id, "the creator of N moved on to N2");
    w.day_of_deletion(&w.a).await;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty(), "O is deleted");
    assert_eq!(w.in_the_vault(&w.a).await.len(), 4);
}

/// The device that keeps the Recovery Key went from `O` to `N2` without
/// writing its escrow while it was in `N`: the origin of `N` never says an
/// escrow named it, that of `N2` does. The creator of `N`, moved on to
/// `N2`, reads the escrow where it is bound and deletes `O` on its day
/// (eighth review, 1 a). Before, it read the origin of `N` and paused
/// `escrow_behind` for ever.
#[tokio::test]
async fn a_creator_beyond_the_vault_made_anew_reads_the_escrow_where_it_is_bound() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    crate::vault::note_escrow(w.b.db(), &w.old).await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.b.bound().await, first.to_id);
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (second.to_id.clone(), second.to_id.clone()));
    // B writes its escrow now: it names `N2`, and its look puts the time
    // into the origin of `N2`.
    crate::vault::note_escrow(w.b.db(), &second.to_id).await;
    w.settle(&w.b).await;
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty(), "O is deleted");
}

/// The vault made anew was made anew in turn and deleted at that course's
/// step 9 before the creator of `N` reached its own: nothing of the course
/// can go on — no tail into a catalogue that is gone, no check against
/// it. The course ends with `superseded`, `O` stays, and nothing is
/// written where `N` was (eighth review, 1 b).
#[tokio::test]
async fn a_creator_whose_vault_made_anew_is_gone_ends_its_course() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    // B's step 9: `N` goes.
    w.day_of_deletion(&w.b).await;
    assert_eq!(w.advance(&w.b, None).await.unwrap().stage, "done");
    assert_eq!(w.catalogues(), std::slice::from_ref(&second.catalogue), "N is gone");
    let before = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::SUPERSEDED)), "{status:?}");
    assert!(w.a.course().await.is_none());
    whole(&before, &w.old_objects(), "O stays");
    assert_eq!(w.catalogues(), std::slice::from_ref(&second.catalogue), "nothing written where N was");
    assert!(w.objects().keys().all(|k| !k.starts_with(&format!("{}/", catalogue_of(&first.catalogue)))));
}

/// The answer of the PUT of the pointer is lost, a device moves to `N` and
/// makes it anew into `X` from there. The creator, back, finds the root
/// naming `X`, whose sealed origin names `N` among its ancestors: its own
/// switch went through, and `N` is the old vault of `X`'s course for its
/// seven days. The course is switched; neither its next step nor a cancel
/// takes `N` away (eighth review, 3). Before, the creator carried into the
/// live `N` as into its copy before the switch and then removed it as a
/// stale catalogue, or its cancel did.
#[tokio::test]
async fn a_lost_switch_then_a_vault_made_from_it_keeps_it() {
    let _turn = TURN.lock().await;
    for how in ["advance", "cancel"] {
        let w = World::new().await;
        let halt = |at: Halt| at == Halt::After(5);
        assert!(w.start(&w.a, Some(&halt)).await.is_err(), "the answer of the PUT is lost");
        let c = w.a.course().await.unwrap();
        assert_eq!(c.stage, stage::CARRYING);
        w.b.sync().await;
        assert_eq!(w.b.bound().await, c.to_id);
        assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
        let x = w.b.course().await.unwrap();
        assert_eq!(w.root_names().await, x.catalogue);
        if how == "advance" {
            let status = w.advance(&w.a, None).await.unwrap();
            assert_eq!(status.stage, stage::SWITCHED, "{status:?}");
        } else {
            let refused = w.cancel(&w.a, false).await.expect_err("switched already");
            assert!(word(refused).contains(words::SWITCHED));
        }
        assert!(w.catalogues().contains(&c.catalogue), "{how}: N stays for the course of X");
        assert_eq!(w.a.course().await.unwrap().stage, stage::SWITCHED);
        w.a.sync().await;
        assert_eq!(w.a.bound().await, x.to_id);
        assert_eq!(w.in_the_vault(&w.a).await.len(), 4);
    }
}

/// A manifest of the catalogue that does not parse (a client still
/// delivering it, a storage that gave it cut short) is no catalogue taken
/// away: the course pauses and goes on when it reads whole (eighth review,
/// 4). Before, the catalogue was removed as cancelled on another device.
#[tokio::test]
async fn a_manifest_that_does_not_parse_is_no_catalogue_taken_away() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let c = w.a.course().await.unwrap();
    assert_eq!(c.stage, stage::CARRYING);
    let key = w.root().join(format!("{}/{MANIFEST_KEY}", catalogue_of(&c.catalogue)));
    let whole_manifest = std::fs::read(&key).unwrap();
    std::fs::write(&key, b"{\"cut").unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause, not an end");
    assert_eq!(status.paused.as_deref(), Some(paused::OFFLINE), "{status:?}");
    assert!(w.catalogues().contains(&c.catalogue));
    std::fs::write(&key, &whole_manifest).unwrap();
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, stage::SWITCHED);
}

/// A course waiting for the network is asked again in a minute, not an
/// hour: its card says it goes on once the connection is back (the QA of
/// rc.3, 2026-12-11: a carry cut off by airplane mode stood for the hour).
#[tokio::test]
async fn a_course_waiting_for_the_network_is_asked_again_in_a_minute() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(next_pass(w.a.db()).await, RETRY, "no course");
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    assert_eq!(next_pass(w.a.db()).await, RETRY, "a course that is not paused");
    let c = w.a.course().await.unwrap();
    let key = w.root().join(format!("{}/{MANIFEST_KEY}", catalogue_of(&c.catalogue)));
    let whole_manifest = std::fs::read(&key).unwrap();
    std::fs::write(&key, b"{\"cut").unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::OFFLINE), "{status:?}");
    assert_eq!(next_pass(w.a.db()).await, OFFLINE_RETRY);
    std::fs::write(&key, &whole_manifest).unwrap();
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    assert_eq!(next_pass(w.a.db()).await, RETRY, "the pause is over");
}

/// The end of a course whose creator left waits for a step that runs: the
/// drop of the course does not race the step's save (eighth review, 5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_course_waits_for_a_running_step() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    veydan_sync_host::join::leave(w.a.db(), w.a.sync.registry()).await.unwrap();
    let step = LANE.lock().await;
    let db = w.a.db().clone();
    let mut ending = tokio::spawn(async move { end_if_left_in_lane(&db, &MemoryBox::default()).await.unwrap() });
    // Generous: the end, unguarded, is done long before.
    let waited = tokio::time::timeout(std::time::Duration::from_secs(2), &mut ending).await;
    assert!(waited.is_err(), "the end waits for the step");
    assert!(w.a.course().await.is_some());
    drop(step);
    assert!(ending.await.unwrap());
    assert!(w.a.course().await.is_none());
}

/// The word of a course that ended is dismissed by the person without the
/// storage, off Veydan Cloud too: before, only a start or a cancel over
/// the ground cleared it, and both are refused off Cloud (eighth review,
/// 8).
#[tokio::test]
async fn an_ended_course_is_dismissed_off_the_cloud() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let sources = w.a.sources();
    let open = w.opener(&w.a);
    let g = Ground { sources: &sources, boxed: &w.a.boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
    w.a.on("folder").await;
    assert_eq!(advance(&g).await.unwrap().ended.as_deref(), Some(ended::NOT_CLOUD));
    // The status kept by the last look still tells the word.
    w.settle(&w.a).await;
    let kept = crate::vault::kept_status(w.a.db()).await.expect("kept");
    assert_eq!(kept.course.and_then(|m| m.ended).as_deref(), Some(ended::NOT_CLOUD));
    assert!(dismiss_ended(w.a.db()).await.unwrap(), "there was one");
    assert_eq!(status_of(w.a.db(), None, true).await, None);
    assert!(!dismiss_ended(w.a.db()).await.unwrap());
    // The look after it fails: the kept answer comes back with its course
    // read now, the word gone (ninth review, H; tenth review, 10).
    let looked = Err(CloudError::new(code::TRANSPORT, "the server did not answer"));
    let status = dismissed_status(w.a.db(), looked).await.expect("the kept answer");
    assert_eq!(status.course, None, "{status:?}");
}

/// Step 9 never deletes an old vault at the root that the root names:
/// whatever put its manifest back, it is the vault in use (eighth review,
/// 9). The pause has a word of its own, `old_in_use` (ninth review, E),
/// and the course goes back to the tail: what was written into the old
/// vault meanwhile is carried and checked again before anything of it
/// goes (tenth review, 5). Before, the course stayed at the deletion and
/// deleted the old vault on a check made before those writes.
#[tokio::test]
async fn step_nine_never_deletes_an_old_vault_the_root_names() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let root_manifest = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let pointer = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    std::fs::write(w.root().join(MANIFEST_KEY), &root_manifest).unwrap();
    let before = w.old_objects();
    let status = w.advance(&w.a, None).await.unwrap();
    // A word of its own: no other device runs a course (ninth review, E).
    assert_eq!(status.paused.as_deref(), Some(paused::OLD_IN_USE), "{status:?}");
    assert!(!status.elsewhere, "{status:?}");
    assert_eq!(status.stage, stage::SWITCHED, "back to the tail");
    whole(&before, &w.old_objects(), "the vault the root names stays");
    // The tail of the day ran all the same (thirteenth review, D).
    assert!(w.a.course().await.unwrap().tail_at > 1, "the tail ran on the day");
    // Within the day the tail waits, and the root is read at every call:
    // the word stays (eleventh review, 6). Before, the next call cleared
    // it and said nothing until the next tail.
    let tail_at = vault::now() as i64;
    sqlx::query("UPDATE cloud_vault_move SET tail_at = ?").bind(tail_at).execute(w.a.db()).await.unwrap();
    let tail_at = tail_at as u64;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OLD_IN_USE)), "{status:?}");
    assert_eq!(w.a.course().await.unwrap().tail_at, tail_at, "no tail within the day");
    // B, still in the old vault the root names, writes into it; the next
    // tail carries it while the root still names the old vault, and the
    // word stays (thirteenth review, D).
    w.b.run("INSERT INTO things (id, name) VALUES ('t-late', 'written while the root named the old vault')").await;
    w.b.sync().await;
    w.day_of_deletion(&w.a).await;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OLD_IN_USE)), "{status:?}");
    assert_eq!(
        w.in_the_vault(&w.a).await.get("t-late").cloned().flatten().as_deref(),
        Some("written while the root named the old vault"),
        "carried while the root names the old vault"
    );
    // The pointer comes back; on the day the tail carries the late row
    // before the old vault goes.
    std::fs::write(w.root().join(MANIFEST_KEY), &pointer).unwrap();
    w.day_of_deletion(&w.a).await;
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, "done");
    assert!(w.old_objects().is_empty());
    assert_eq!(
        w.in_the_vault(&w.a).await.get("t-late").cloned().flatten().as_deref(),
        Some("written while the root named the old vault")
    );
}

/// The course stopped between the save of the deletion and the deletion,
/// and the root does not read (cut short, still being written): the call
/// fails and the course stays, its row and the key of the old vault with
/// it (eleventh review, 1). Before, the failure was taken for none and the
/// course forgotten: the old vault stayed for good, under the passphrase
/// of before, and nothing ever deleted it.
#[tokio::test]
async fn a_root_that_does_not_read_at_the_deletion_keeps_the_course() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    let pointer = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    w.day_of_deletion(&w.a).await;
    std::fs::write(w.root().join(MANIFEST_KEY), b"{\"v\": 1, \"vault_id\"").unwrap();
    let before = w.old_objects();
    // Switched, past the day: the root that does not read is the pause
    // offline too, not a bare failure (thirteenth review, D).
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OFFLINE)), "{status:?}");
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.a.db()).await.unwrap();
    // A pause the status tells, not a bare failure (twelfth review, 6).
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::DELETING, Some(paused::OFFLINE)), "{status:?}");
    let c = w.a.course().await.expect("the course stays");
    assert_eq!(c.stage, stage::DELETING);
    whole(&before, &w.old_objects(), "nothing of the old vault goes");
    // The root reads again: the deletion goes.
    std::fs::write(w.root().join(MANIFEST_KEY), &pointer).unwrap();
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, "done");
    assert!(w.old_objects().is_empty());
}

/// A root whose words, quoted back by the parser, are those of this
/// device's own failures is still a root of the storage that does not
/// read: the pause offline, the course kept, never a bare failure. Before,
/// the words of the error decided (fourteenth review, 3).
#[tokio::test]
async fn a_root_in_the_words_of_the_data_file_is_still_the_storage() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    let pointer = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    w.day_of_deletion(&w.a).await;
    std::fs::write(w.root().join(MANIFEST_KEY), b"{\"version\": \"halted: the data file\"}").unwrap();
    let before = w.old_objects();
    let status = w.advance(&w.a, None).await.expect("a pause, not a bare failure");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OFFLINE)), "{status:?}");
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.a.db()).await.unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause, not a bare failure");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::DELETING, Some(paused::OFFLINE)), "{status:?}");
    whole(&before, &w.old_objects(), "nothing of the old vault goes");
    std::fs::write(w.root().join(MANIFEST_KEY), &pointer).unwrap();
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, "done");
}

/// In switched, the manifest of `N` gone while the root does not read:
/// the pause offline, as at the deletion, never a bare failure (fourteenth
/// review, 2).
#[tokio::test]
async fn a_root_that_does_not_read_while_the_new_manifest_is_gone_is_offline() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    let key = w.root().join(format!("{}/{MANIFEST_KEY}", catalogue_of(&c.catalogue)));
    let manifest = std::fs::read(&key).unwrap();
    let pointer = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    std::fs::remove_file(&key).unwrap();
    std::fs::write(w.root().join(MANIFEST_KEY), b"{\"v\": 1, \"vault_id\"").unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause, not a bare failure");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OFFLINE)), "{status:?}");
    assert_eq!(w.a.course().await.expect("the course stays").stage, stage::SWITCHED);
    assert!(!key.exists(), "nothing put back while the root does not read");
    // The root reads again: the creator puts back the manifest it keeps.
    std::fs::write(w.root().join(MANIFEST_KEY), &pointer).unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::OFFLINE), "{status:?}");
    assert_eq!(std::fs::read(&key).unwrap(), manifest);
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, stage::SWITCHED);
}

/// The old vault in a catalogue (a vault made anew twice): the root that
/// names it again keeps it whole the same way (ninth review, E; tenth
/// review, 10).
#[tokio::test]
async fn step_nine_never_deletes_an_old_vault_in_a_catalogue_the_root_names() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    let to_first = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    w.b.sync().await;
    w.day_of_deletion(&w.b).await;
    std::fs::write(w.root().join(MANIFEST_KEY), &to_first).unwrap();
    let of_first = |objects: BTreeMap<String, Vec<u8>>| -> BTreeMap<String, Vec<u8>> {
        let prefix = format!("{}/", catalogue_of(&first.catalogue));
        objects.into_iter().filter(|(k, _)| k.starts_with(&prefix)).collect()
    };
    let before = of_first(w.objects());
    let status = w.advance(&w.b, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OLD_IN_USE)), "{status:?}");
    assert!(!status.elsewhere);
    whole(&before, &of_first(w.objects()), "the catalogue the root names stays");
}

/// The manifest of `N` is not there for one read while the root still
/// names its catalogue — a cancel of another device takes it away, finds
/// the root naming it and puts it back: that is no vault made anew in turn
/// and deleted. The course pauses and goes on (ninth review, A). Before,
/// it ended `superseded` on that one read.
#[tokio::test]
async fn a_manifest_gone_for_a_moment_while_the_root_names_it_is_no_end() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    let key = w.root().join(format!("{}/{MANIFEST_KEY}", catalogue_of(&c.catalogue)));
    let manifest = std::fs::read(&key).unwrap();
    std::fs::remove_file(&key).unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause, not an end");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OFFLINE)), "{status:?}");
    // Lost for good, not for a moment: the creator put it back (tenth
    // review, 6), and the next step goes on.
    assert_eq!(std::fs::read(&key).ok(), Some(manifest));
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, None), "{status:?}");
}

/// The escrow named `N` while the device of the Recovery Key was there,
/// and nobody wrote it for `N2`: the creator, moved on to `N2`, takes the
/// word of the origin of `N` as before (ninth review, B). Before, it read
/// the origin of `N2` alone and paused `escrow_behind`.
#[tokio::test]
async fn a_creator_beyond_the_vault_made_anew_takes_the_escrow_that_named_it() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    // B keeps the Recovery Key: its escrow names `N`, and its look puts
    // the time into the origin of `N`.
    crate::vault::note_escrow(w.b.db(), &first.to_id).await;
    w.settle(&w.b).await;
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.a.bound().await, second.to_id);
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty(), "O is deleted");
}

/// The answer of the switch is lost, the secret of the account is reset,
/// and a device made `N` anew into `X` under the new generation; the
/// creator is not confirmed yet, so no key of it opens `X`. That is a
/// doubt, not «not made from `N`»: the creator pauses and `N` stays, by
/// its next step and by a cancel (ninth review, C). Before, it carried
/// into the live `N` and removed it as a stale catalogue.
#[tokio::test]
async fn a_vault_made_from_ours_that_this_device_cannot_open_keeps_it() {
    let _turn = TURN.lock().await;
    for how in ["advance", "cancel"] {
        let w = World::new().await;
        let halt = |at: Halt| at == Halt::After(5);
        assert!(w.start(&w.a, Some(&halt)).await.is_err(), "the answer of the PUT is lost");
        let c = w.a.course().await.unwrap();
        w.b.sync().await;
        assert_eq!(w.b.bound().await, c.to_id);
        // The secret is reset on B: generation 2. A hears of it and is to
        // be confirmed.
        *w.b.pq.earlier.lock().unwrap() = vec![(1, K1)];
        w.b.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
        w.a.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(2, K2)));
        // The messenger tells of the change, as `watch` forgets for it.
        vault::forget_fresh(w.a.db()).await;
        let started = w.start(&w.b, None).await;
        assert_eq!(started.unwrap().stage, stage::SWITCHED);
        let x = w.b.course().await.unwrap();
        assert_eq!(w.root_names().await, x.catalogue);
        if how == "advance" {
            let status = w.advance(&w.a, None).await.expect("a pause");
            // A word of its own and its way out: confirm this device
            // (tenth review, 4).
            assert_eq!(status.paused.as_deref(), Some(paused::SUCCESSOR_CLOSED), "{status:?}");
            assert_eq!(status.way_out.as_deref(), Some(way_out::CONFIRM_DEVICE), "{status:?}");
            let told = w.settle(&w.a).await.course.expect("the course");
            assert_eq!(told.way_out.as_deref(), Some(way_out::CONFIRM_DEVICE), "{told:?}");
            // A device that holds the secret the relays name now, of which
            // no key opens `X`, is no device to be confirmed: no way out
            // but leaving the sync (eleventh review, 7).
            w.a.pq.set(Stand::Secret(2, [0x5e; 32]), Some(Stand::Secret(2, [0x5e; 32])));
            vault::forget_fresh(w.a.db()).await;
            let status = w.advance(&w.a, None).await.expect("a pause");
            assert_eq!(status.paused.as_deref(), Some(paused::SUCCESSOR_CLOSED), "{status:?}");
            let told = w.settle(&w.a).await.course.expect("the course");
            assert_eq!((told.paused.as_deref(), told.way_out.as_deref()), (Some(paused::SUCCESSOR_CLOSED), None), "{told:?}");
        } else {
            assert!(w.cancel(&w.a, false).await.is_err(), "no cancel on a doubt");
        }
        assert!(w.catalogues().contains(&c.catalogue), "{how}: N stays");
        assert!(w.a.course().await.is_some());
    }
}

/// The secret of the account changed on the creator before its switch: the
/// origin it would seal is of a generation gone. The course pauses
/// `not_holder`, and its way out is a cancel, which takes the catalogue
/// and leaves the old vault (eleventh review, 7). Before, the pause had no
/// way out.
#[tokio::test]
async fn a_secret_changed_before_the_switch_pauses_with_cancel_as_the_way_out() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err(), "halted after the catalogue");
    let c = w.a.course().await.unwrap();
    let before = w.old_objects();
    *w.a.pq.earlier.lock().unwrap() = vec![(1, K1)];
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::CARRYING, Some(paused::NOT_HOLDER)), "{status:?}");
    assert_eq!(status.way_out.as_deref(), Some(way_out::CANCEL), "{status:?}");
    w.cancel(&w.a, false).await.expect("the way out");
    assert!(w.a.course().await.is_none());
    assert!(!w.catalogues().contains(&c.catalogue));
    whole(&before, &w.old_objects(), "the old vault stays");
}

/// After this device wrote the pointer, the root names a vault whose
/// manifest is not there, or whose origin is not there (the second PUT of
/// a creator failed): that is a doubt, never «not made from `N`». The
/// course pauses and `N` stays — in the stale arm of the switch, by a
/// cancel, and before the rounds (tenth review, 3). Before, each of them
/// removed the live `N`.
#[tokio::test]
async fn a_vault_the_root_names_that_cannot_be_told_keeps_ours() {
    let _turn = TURN.lock().await;
    // The stale arm: the root went back to `O`, and while the rounds run
    // names a vault with no manifest, or no vault at all (eleventh review,
    // 5).
    for root_is in ["x", "nothing"] {
        let w = World::new().await;
        let halt = |at: Halt| at == Halt::After(5);
        let root_manifest = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
        assert!(w.start(&w.a, Some(&halt)).await.is_err(), "the answer of the PUT is lost");
        let c = w.a.course().await.unwrap();
        std::fs::write(w.root().join(MANIFEST_KEY), &root_manifest).unwrap();
        let x = "5a".repeat(16);
        let (pointer, _) = Manifest::create_with_id(&x, "a passphrase thrown away").unwrap();
        let pointer = pointer.to_json().unwrap();
        let root = w.root();
        let repoint = move |at: Halt| {
            if at == Halt::After(3) {
                match root_is {
                    "x" => std::fs::write(root.join(MANIFEST_KEY), &pointer).unwrap(),
                    _ => std::fs::remove_file(root.join(MANIFEST_KEY)).unwrap(),
                }
            }
            false
        };
        let status = w.advance(&w.a, Some(&repoint)).await.expect("a pause");
        assert_eq!(status.paused.as_deref(), Some(paused::OFFLINE), "{root_is}: {status:?}");
        assert!(w.catalogues().contains(&c.catalogue), "{root_is}: the stale arm: N stays");
        assert!(w.cancel(&w.a, false).await.is_err(), "{root_is}: no cancel on a doubt");
        assert!(w.catalogues().contains(&c.catalogue), "{root_is}: the cancel keeps N");
        assert!(w.a.course().await.is_some(), "{root_is}");
    }
    // The manifest of `X` gone for one read, then the origin of `X` gone.
    for gone in ["manifest", "origin"] {
        let w = World::new().await;
        let halt = |at: Halt| at == Halt::After(5);
        assert!(w.start(&w.a, Some(&halt)).await.is_err(), "the answer of the PUT is lost");
        let c = w.a.course().await.unwrap();
        w.b.sync().await;
        assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
        let x = w.b.course().await.unwrap();
        let key = w.root().join(format!(
            "{}/{}",
            catalogue_of(&x.catalogue),
            if gone == "manifest" { MANIFEST_KEY } else { veydan_sync::origin::ORIGIN_KEY }
        ));
        let bytes = std::fs::read(&key).unwrap();
        std::fs::remove_file(&key).unwrap();
        assert!(w.cancel(&w.a, false).await.is_err(), "{gone}: no cancel on a doubt");
        assert!(w.catalogues().contains(&c.catalogue), "{gone}: the cancel keeps N");
        let status = w.advance(&w.a, None).await.expect("a pause");
        assert_eq!(status.paused.as_deref(), Some(paused::OFFLINE), "{gone}: {status:?}");
        assert!(w.catalogues().contains(&c.catalogue), "{gone}: the step keeps N");
        std::fs::write(&key, &bytes).unwrap();
        assert_eq!(w.advance(&w.a, None).await.unwrap().stage, stage::SWITCHED, "{gone}");
    }
}

/// A creator that left sync, or left Veydan Cloud, ends its course after
/// the switch with the reason in the status; the old vault stays (seventh
/// review, F1). Before, the course waited for a binding that never came.
#[tokio::test]
async fn a_creator_that_left_ends_its_course_with_a_reason() {
    let _turn = TURN.lock().await;
    for how in ["left", "not_cloud"] {
        let w = World::new().await;
        assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
        w.a.sync().await;
        let old = w.old_objects();
        w.day_of_deletion(&w.a).await;
        let status = if how == "left" {
            veydan_sync_host::join::leave(w.a.db(), w.a.sync.registry()).await.unwrap();
            w.advance(&w.a, None).await.unwrap()
        } else {
            let sources = w.a.sources();
            let open = w.opener(&w.a);
            let g = Ground { sources: &sources, boxed: &w.a.boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
            w.a.on("folder").await;
            advance(&g).await.unwrap()
        };
        assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(how)), "{status:?}");
        assert!(w.a.course().await.is_none());
        whole(&old, &w.old_objects(), "the old vault stays");
        w.a.on(config::CLOUD_BACKEND).await;
        let seen = w.settle(&w.a).await;
        assert_eq!(seen.course.and_then(|m| m.ended).as_deref(), Some(how), "the status keeps the reason");
    }
}

/// After the day of the deletion, a course that cannot delete yet (here:
/// the creator has not moved) runs its tail and its full reads once a day,
/// not every hour (fourth review, finding 6).
#[tokio::test]
async fn after_the_day_of_deletion_the_tail_runs_once_a_day() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let now = vault::now() as i64;
    sqlx::query("UPDATE cloud_vault_move SET delete_at = ?, tail_at = ?")
        .bind(now - 7200)
        .bind(now - 3600)
        .execute(w.a.db())
        .await
        .unwrap();
    w.advance(&w.a, None).await.unwrap();
    assert_eq!(w.a.course().await.unwrap().tail_at as i64, now - 3600, "no tail within the day");
    sqlx::query("UPDATE cloud_vault_move SET tail_at = ?").bind(now - 25 * 3600).execute(w.a.db()).await.unwrap();
    w.advance(&w.a, None).await.unwrap();
    assert!(w.a.course().await.unwrap().tail_at as i64 >= now, "a day later it runs");
}

/// The old vault is not deleted while the escrow of the twelve words names
/// it (fourth review, finding 5): a restore by such an escrow without the
/// secret, or older than a reset, would find nothing. It goes once the
/// device that keeps the Recovery Key moved and its escrow names the new
/// vault, or when the account has no escrow.
#[tokio::test]
async fn the_old_vault_waits_for_the_escrow_to_name_the_new_one() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    // B keeps the Recovery Key: its escrow names the old vault.
    crate::vault::note_escrow(w.b.db(), &w.old).await;
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let course = w.a.course().await.unwrap();
    w.a.sync().await;
    assert_eq!(w.a.bound().await, course.to_id);
    let before = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::ESCROW_BEHIND)));
    assert_eq!(w.settle(&w.a).await.course.and_then(|m| m.paused).as_deref(), Some(paused::ESCROW_BEHIND));
    whole(&before, &w.old_objects(), "kept for the escrow");
    // B moves and writes its escrow, which names the new vault; its look
    // puts the time beside the seal of the origin.
    w.b.sync().await;
    assert_eq!(w.b.bound().await, course.to_id);
    crate::vault::note_escrow(w.b.db(), &course.to_id).await;
    w.settle(&w.b).await;
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());

    // An account without an escrow does not wait.
    fake.usage_escrow(None);
    let w = World::new().await;
    w.start(&w.a, None).await.unwrap();
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    assert_eq!(w.advance_escrow(&w.a, &fake).await.unwrap().stage, "done");
}

/// Past the day of the deletion the root is read before the escrow is
/// asked: a root that names the old vault again is told as `old_in_use`
/// at every call, on a day without the tail too, and not hidden behind
/// `escrow_behind` (twelfth review, 5).
#[tokio::test]
async fn the_root_is_read_before_the_escrow_on_the_day_of_deletion() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    crate::vault::note_escrow(w.b.db(), &w.old).await;
    let root_manifest = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    // The tail ran that day; the root names the old vault again.
    sqlx::query("UPDATE cloud_vault_move SET tail_at = ?").bind(vault::now() as i64).execute(w.a.db()).await.unwrap();
    std::fs::write(w.root().join(MANIFEST_KEY), &root_manifest).unwrap();
    let before = w.old_objects();
    for _ in 0..2 {
        let status = w.advance_escrow(&w.a, &fake).await.unwrap();
        assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OLD_IN_USE)), "{status:?}");
    }
    whole(&before, &w.old_objects(), "the vault the root names stays");
}

/// A course here, or on another device, is no time to offer making the
/// vault anew: the start would refuse it (twelfth review, 4).
#[tokio::test]
async fn no_vault_made_anew_is_offered_while_a_course_runs() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    // The vault is exposed by an escrow under words shared once, issued
    // anew since with no share out: what lifts it is making it anew.
    for d in [&w.a, &w.b] {
        crate::vault::note_exposed(d.db(), &w.old, crate::vault::exposed::ESCROW_SHARES).await;
        crate::vault::note_shares(d.db(), "the address of the words", false).await;
    }
    let offered = w.settle(&w.a).await;
    assert_eq!(offered.remedy.as_deref(), Some(crate::vault::remedy::RECREATE), "{offered:?}");
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err(), "halted with the course under way");
    let status = w.settle(&w.a).await;
    assert!(status.warning.is_some() && status.course.is_some(), "{status:?}");
    assert_eq!(status.remedy, None, "{status:?}");
    // Another device that met the catalogue of the course (its start was
    // refused `elsewhere`): no offer there either.
    assert!(w.start(&w.b, None).await.is_err(), "a course runs elsewhere");
    let there = w.settle(&w.b).await;
    assert!(there.course.as_ref().is_some_and(|m| m.elsewhere), "{there:?}");
    assert_eq!(there.remedy, None, "{there:?}");
    w.cancel(&w.a, false).await.expect("cancelled");
    assert_eq!(w.settle(&w.a).await.remedy.as_deref(), Some(crate::vault::remedy::RECREATE));
    // On B the flag of the course met there goes with the catalogue: no
    // course shown that does not run, and the offer is back (thirteenth
    // review, A).
    let there = w.settle(&w.b).await;
    assert_eq!(there.course, None, "{there:?}");
    assert_eq!(there.remedy.as_deref(), Some(crate::vault::remedy::RECREATE), "{there:?}");
}

/// The QA of 2026-12-10 (E1, E2): Chat and Space on a phone offered to
/// re-encrypt a vault that keeps records of Space on a computer, read every
/// log for a minute and refused with no line in the log. A device that
/// knows the vault keeps kinds no part of it owns — its cycles of sync met
/// them, or a start of it read them — says so in the status
/// (`types_unknown`), offers no re-encryption, and a start of it is refused
/// before any log is read; every refusal of a start is a line of the log.
/// A build that owns the kinds offers it again.
#[tokio::test]
async fn a_vault_with_kinds_no_part_owns_is_not_offered_and_refused_at_once() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let binding = config::load_binding(w.a.db()).await.unwrap();
    let vmk = Vmk::from_base64(&binding.vmk_b64).unwrap();
    // Two devices of a product without the things: `chat` syncs, `phone`
    // was only bound and has pulled nothing yet.
    let (chat, phone) = (Device::without_things(w.folder.path()).await, Device::without_things(w.folder.path()).await);
    for d in [&chat, &phone] {
        veydan_sync_host::join::bind(d.db(), d.sync.registry(), &w.old, &vmk).await.unwrap();
    }
    // What lifts the warning is a re-encryption (as in the test above).
    for d in [&w.a, &chat, &phone] {
        crate::vault::note_exposed(d.db(), &w.old, crate::vault::exposed::ESCROW_SHARES).await;
        crate::vault::note_shares(d.db(), "the address of the words", false).await;
    }
    let no_things = |kind: &str| kind != "thing";

    // The cycles of `chat` pulled the things of `a`: noted, not offered.
    chat.sync().await;
    assert_eq!(veydan_sync_host::state::kinds_unknown(chat.db(), &w.old).await, ["thing"]);
    let status = w.settle(&chat).await;
    assert!(status.warning.is_some(), "{status:?}");
    assert_eq!((status.types_unknown.as_slice(), status.remedy.as_deref()), (&["thing".to_string()][..], None));
    // A start of it is refused before any log is read, and said in the log.
    SAID.lock().unwrap().clear();
    let refused = w.start_on(&chat, &ready(), &no_things, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::TYPES_UNKNOWN) && refused.contains("noted before"), "{refused}");
    let said = SAID.lock().unwrap().clone();
    assert!(
        said.iter().any(|line| line.contains(words::TYPES_UNKNOWN) && line.contains("thing")),
        "the refusal is a line of the log with its reason: {said:?}"
    );
    assert!(chat.course().await.is_none());

    // Space on the computer owns them: offered there.
    let space = w.settle(&w.a).await;
    assert_eq!((space.types_unknown.len(), space.remedy.as_deref()), (0, Some(crate::vault::remedy::RECREATE)));

    // `phone` pulled nothing: it cannot tell, so it offers; its start reads
    // every log, refuses, notes the kind, and the next look offers no more.
    let before = w.settle(&phone).await;
    assert_eq!((before.types_unknown.len(), before.remedy.as_deref()), (0, Some(crate::vault::remedy::RECREATE)));
    let refused = w.start_on(&phone, &ready(), &no_things, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::TYPES_UNKNOWN) && !refused.contains("noted before"), "{refused}");
    let after = w.settle(&phone).await;
    assert_eq!((after.types_unknown.as_slice(), after.remedy.as_deref()), (&["thing".to_string()][..], None));
    let again = w.start_on(&phone, &ready(), &no_things, None).await.map_err(word).unwrap_err();
    assert!(again.contains("noted before"), "{again}");

    // An update that brings the module of the things: at its start the note
    // goes, and the re-encryption is offered again.
    veydan_sync_host::state::forget_owned_kinds(phone.db(), w.a.sync.registry()).await.unwrap();
    let updated = w.settle(&phone).await;
    assert_eq!((updated.types_unknown.len(), updated.remedy.as_deref()), (0, Some(crate::vault::remedy::RECREATE)));
}

/// №12 of the review of 2026-12-12: words issued anew while trusted
/// people are set up on the device go to the same set, and the remedy
/// «issue the words anew» came back each time. The status leads through
/// the owner's four steps instead, by what this device does — turn them
/// off, issue the words anew, re-encrypt the vault, set them up again —
/// each the first one not done, and through the real look, start and
/// moves of the devices. A device with no set has no steps.
#[tokio::test]
async fn the_four_steps_lead_the_vault_out_of_the_way_of_the_trusted_people() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    settings::set(w.a.db(), LAYOUT_KEY, "2").await.unwrap();
    let set = serde_json::json!({ "k": 2, "n": 3, "generation": 1, "people": [], "updated_at": 1 }).to_string();
    let people = |on: bool| {
        let (a, set) = (&w.a, set.clone());
        async move {
            match on {
                true => a.boxed.put(crate::social::KEY_TRUSTEES, set.as_bytes()).await.unwrap(),
                false => a.boxed.delete(crate::social::KEY_TRUSTEES).await.unwrap(),
            }
            crate::vault::note_trusted_here(a.db(), &a.boxed).await;
        }
    };
    let step = |s: &VaultStatus| (s.remedy.clone(), s.trusted_step);
    let reissue = Some(crate::vault::remedy::REISSUE_WORDS.to_string());
    // `a` keeps the words, their shares went classically to the people set
    // up on it: the vault is exposed to them.
    crate::vault::note_exposed(w.a.db(), &w.old, crate::vault::exposed::ESCROW_SHARES).await;
    crate::vault::note_shares(w.a.db(), "the words of a", true).await;
    people(true).await;
    assert_eq!(step(&w.settle(&w.a).await), (reissue.clone(), 1));
    // Issued anew with the set in place, the words go to it again: the
    // same remedy, still the first step (the circle the person was in).
    crate::vault::note_shares(w.a.db(), "words dealt to the same set", true).await;
    assert_eq!(step(&w.settle(&w.a).await), (reissue.clone(), 1));
    assert_eq!(w.settle(&w.b).await.trusted_step, 0, "no set on b");

    // 1. Turned off: the words are next.
    people(false).await;
    assert_eq!(step(&w.settle(&w.a).await), (reissue.clone(), 2));
    // 2. Issued anew with nobody to share them: the re-encryption is next.
    crate::vault::note_shares(w.a.db(), "words of nobody", false).await;
    assert_eq!(step(&w.settle(&w.a).await), (Some(crate::vault::remedy::RECREATE.to_string()), 3));
    // 3. Started as the card starts it: the step stands while the course
    // runs, until this device is in the vault made anew.
    let course = w.start(&w.a, None).await.unwrap();
    assert_eq!(course.stage, stage::SWITCHED, "{course:?}");
    assert_eq!(w.settle(&w.a).await.trusted_step, 3);
    w.a.sync().await;
    w.b.sync().await;
    w.a.sync().await;
    let status = w.settle(&w.a).await;
    assert!(status.closed && status.warning.is_none(), "{status:?}");
    assert_eq!(status.trusted_step, 4, "the people are to be set up again");
    // 4. Set up again: the steps are done, and turning them off beside a
    // closed vault begins none.
    people(true).await;
    assert_eq!(w.settle(&w.a).await.trusted_step, 0);
    people(false).await;
    assert_eq!(w.settle(&w.a).await.trusted_step, 0);
    assert_eq!(w.settle(&w.b).await.trusted_step, 0);
}

/// №13 of the review of 2026-12-12: the seed phrase was issued on a phone
/// that is gone, and the other devices keep none. They were told to
/// re-encrypt on «the device that keeps your seed phrase», which is no
/// more. Words issued here lead to the re-encryption here — said
/// (`reissue_here`) only where its start then follows: not on a device
/// whose vault keeps kinds of record no part of it owns, which is told
/// where it is done. Through the real look and the real start.
#[tokio::test]
async fn new_words_are_offered_here_only_where_the_vault_is_made_anew_here_next() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    settings::set(w.a.db(), LAYOUT_KEY, "2").await.unwrap();
    let binding = config::load_binding(w.a.db()).await.unwrap();
    let vmk = Vmk::from_base64(&binding.vmk_b64).unwrap();
    let chat = Device::without_things(w.folder.path()).await;
    veydan_sync_host::join::bind(chat.db(), chat.sync.registry(), &w.old, &vmk).await.unwrap();
    chat.sync().await;
    for d in [&w.a, &chat] {
        crate::vault::note_exposed(d.db(), &w.old, crate::vault::exposed::ESCROW_SHARES).await;
    }
    let elsewhere = Some(crate::vault::remedy::REISSUE_WORDS_ELSEWHERE.to_string());

    // No words here, no card of a device that keeps them.
    let status = w.settle(&w.a).await;
    assert_eq!((status.remedy.clone(), status.reissue_here), (elsewhere.clone(), true), "{status:?}");
    let status = w.settle(&chat).await;
    assert_eq!((status.remedy.clone(), status.reissue_here), (elsewhere.clone(), false), "{status:?}");
    assert_eq!(status.types_unknown, ["thing"]);
    // What words issued on Chat would lead to: no re-encryption there.
    crate::vault::note_shares(chat.db(), "words issued on chat", false).await;
    assert_eq!(w.settle(&chat).await.remedy, None);

    // Words issued on `a`, as the reissue notes them: the re-encryption is
    // offered here, and its start is not refused.
    crate::vault::note_shares(w.a.db(), "words issued on a", false).await;
    let status = w.settle(&w.a).await;
    assert_eq!((status.remedy.as_deref(), status.reissue_here), (Some(crate::vault::remedy::RECREATE), false));
    let course = w.start(&w.a, None).await.unwrap();
    assert_eq!(course.stage, stage::SWITCHED, "{course:?}");
}

/// The time of the escrow in the origin of the vault made anew is put by
/// the clock of the device that wrote it, which is not the creator's:
/// that the field is there is enough (fifth review, C). A device whose
/// clock is days behind still lets the old vault go.
#[tokio::test]
async fn the_escrow_of_another_device_is_not_weighed_by_its_clock() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    crate::vault::note_escrow(w.b.db(), &w.old).await;
    w.start(&w.a, None).await.unwrap();
    let course = w.a.course().await.unwrap();
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    w.b.sync().await;
    assert_eq!(w.b.bound().await, course.to_id);
    // B writes its escrow, which names the new vault, at a clock a week
    // behind the creator's.
    let behind = course.switched_at.saturating_sub(7 * 24 * 3600);
    settings::set_json(w.b.db(), "cloud_vault_escrow_at", &(course.to_id.clone(), behind)).await.unwrap();
    w.settle(&w.b).await;
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
}

/// Whether the account has an escrow is not whether it has trusted
/// people (fifth review, A): `recovery.configured` of `GET /account` is
/// the config of the trusted people, and an account with a Recovery Key
/// and none says «no». The creator asks the vault server — the line
/// `escrow` of the breakdown of `GET /vault/v1/usage`, a host that never
/// counted is a doubt — its own box, and the trusted people; any of them
/// keeps the old vault. Through the real client and its parse of the
/// answers, against the fake of the server.
#[tokio::test]
async fn an_escrow_without_trusted_people_keeps_the_old_vault() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let api = fake.client();
    let w = World::new().await;
    w.start(&w.a, None).await.unwrap();
    w.a.sync().await;
    let before = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let behind = |status: MoveStatus| status.paused.as_deref() == Some(paused::ESCROW_BEHIND);
    // The Recovery Key lies on a device that has not moved; no trusted
    // people. Its escrow is put at the host, the real write, and the
    // host's count lists it (sixth review, 10).
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.refresh(false).await.unwrap(), "put");
    assert_eq!(fake.escrows().len(), 1);
    fake.reconcile();
    assert!(!api.account().await.unwrap().recovery.is_some_and(|r| r.configured));
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    // The way out for the screens when the device with the key never
    // moves: a reissue here (fifth review, D).
    assert_eq!(serde_json::to_value(&status).unwrap()["way_out"], "recovery_key_reissue");
    assert!(behind(status), "a line escrow in the breakdown");
    let settled = w.settle(&w.a).await.course.unwrap();
    assert_eq!(serde_json::to_value(&settled).unwrap()["way_out"], "recovery_key_reissue");
    whole(&before, &w.old_objects(), "kept for the escrow");
    // The escrow is taken away; the host's count says so.
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();
    assert!(b.store.delete(&address).await.unwrap());
    fake.reconcile();
    // What the box of the creator keeps of the escrow does not read: a
    // doubt, the pause with its way out, never a pause `offline` for good
    // (sixth review, 6). (A closed box pauses `locked` before this step.)
    w.a.boxed.put(crate::escrow::KEY_ESCROW_STATE, b"not a state").await.unwrap();
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(serde_json::to_value(&status).unwrap()["way_out"], "recovery_key_reissue");
    assert!(behind(status), "a box that does not answer");
    w.a.boxed.delete(crate::escrow::KEY_ESCROW_STATE).await.unwrap();
    // The trusted people need an escrow.
    fake.set_config(2, 3, 1);
    assert!(behind(w.advance_escrow(&w.a, &fake).await.unwrap()), "trusted people");
    whole(&before, &w.old_objects(), "kept for the escrow");
    // Nothing tells of one: the old vault goes.
    fake.clear_config();
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done");
    assert!(serde_json::to_value(&status).unwrap().get("way_out").is_none(), "no pause, no way out");
    assert!(w.old_objects().is_empty());
}

/// The storage host is asked what the account holds (round 8, C): the
/// count of the breakdown is an hour behind, and an escrow written since
/// the last count was in no line of it — the old vault went while the
/// escrow named it. A host that speaks for its own rows alone and names
/// none, and one that does not tell, are weighed by the count as before;
/// a host that speaks for every host of its bucket and names none is «no»
/// whatever the count still says.
#[tokio::test]
async fn the_storage_host_tells_whether_the_account_has_an_escrow() {
    use crate::escrow::EscrowStore as _;
    use crate::fake::Told;
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let api = fake.client();
    let w = World::new().await;
    w.start(&w.a, None).await.unwrap();
    w.a.sync().await;
    let before = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let behind = |status: MoveStatus| status.paused.as_deref() == Some(paused::ESCROW_BEHIND);
    let counted = |usage: Usage| usage.breakdown.iter().any(|line| line.prefix == "escrow");
    // The host counted the account, and then a device that has not moved
    // wrote its escrow: the count has no line of it.
    fake.reconcile();
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.refresh(false).await.unwrap(), "put");
    assert!(!counted(api.usage().await.unwrap()), "the count is behind");
    assert!(behind(w.advance_escrow(&w.a, &fake).await.unwrap()), "the host holds a record the count has not seen");
    whole(&before, &w.old_objects(), "kept for the escrow");
    // The host counts it. One that speaks for its own rows alone, or does
    // not tell at all, is weighed by the count.
    fake.reconcile();
    for told in [Told::OwnRows, Told::Nothing] {
        fake.escrow_told(told);
        assert!(behind(w.advance_escrow(&w.a, &fake).await.unwrap()), "the line of the count");
    }
    // The escrow is taken away, and the count still has its line.
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();
    assert!(b.store.delete(&address).await.unwrap());
    assert!(counted(api.usage().await.unwrap()), "the count is behind");
    fake.escrow_told(Told::OwnRows);
    assert!(behind(w.advance_escrow(&w.a, &fake).await.unwrap()), "no leave to drop the count: the host speaks for itself alone");
    whole(&before, &w.old_objects(), "kept for the escrow");
    // The lists of the bucket are whole and name no record: none exists.
    fake.escrow_told(Told::Whole);
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
}

/// The escrow of a device as `recovery::refresh_escrow` writes it: the
/// real `escrow::refresh`, its Recovery Key in the box of the device, over
/// the store of the fake server.
struct EscrowOf<'x> {
    device: &'x Device,
    store: crate::escrow::HttpEscrowStore,
    lock: veydan_lock::Lock,
}

impl<'x> EscrowOf<'x> {
    async fn holding(device: &'x Device, fake: &crate::fake::Fake) -> EscrowOf<'x> {
        let rk = veydan_recovery::RecoveryKey::generate().unwrap();
        crate::escrow::save_rk(&device.boxed, &rk, 1).await.unwrap();
        let store = crate::escrow::HttpEscrowStore::new(fake.vault_hosts(), Arc::new(crate::fake::FixedSigner));
        EscrowOf { device, store, lock: veydan_lock::Lock::new(device.db().clone()) }
    }
}

impl Refresh for EscrowOf<'_> {
    fn refresh(&self, force: bool) -> BoxFuture<'_, Result<bool, CloudError>> {
        Box::pin(async move {
            let sources =
                crate::escrow::Sources { lock: &self.lock, db: self.device.db(), signer: &TestSigner, pq: None, api: None, notes: None };
            // As `recovery::refresh_escrow_with` of the app.
            crate::overwritten::refresh(&sources, &self.store, &self.device.boxed, force).await
        })
    }
}

/// A creator that keeps the Recovery Key itself does not wait for a day
/// and a way out (sixth review, 7): its course writes the escrow at once,
/// the escrow names the new vault, and the old vault goes in the same
/// pass. Before, it paused `escrow_behind` and offered a reissue.
#[tokio::test]
async fn a_creator_with_the_recovery_key_writes_its_escrow_at_once() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    let course = w.a.course().await.unwrap();
    w.a.sync().await;
    assert_eq!(w.a.bound().await, course.to_id);
    w.day_of_deletion(&w.a).await;
    assert!(fake.escrows().is_empty());
    let status = w.advance_refreshing(&w.a, &fake, &a).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
    assert_eq!(fake.escrows().len(), 1, "the escrow is at the host");
}

/// The write of the escrow at the step of the deletion is refused by the
/// server — not the network (seventh review, F4): the pause is not
/// `offline` for good. Nor `escrow_behind` with the reissue for a way out
/// (third review of pq/recreate-fixes, m2): new words do not mend a quota;
/// the pause is `escrow_refused`, and says what the server said.
#[tokio::test]
async fn a_refused_write_of_the_escrow_is_no_pause_offline() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    fake.refuse_escrow(Some("quota_exceeded"));
    let status = w.advance_refreshing(&w.a, &fake, &a).await.unwrap();
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_REFUSED), "{status:?}");
    assert_eq!(status.way_out, None, "{status:?}");
    assert!(status.why.as_deref().is_some_and(|why| why.contains("quota_exceeded")), "{status:?}");
    assert!(!w.old_objects().is_empty(), "the old vault stays");
    fake.refuse_escrow(None);
    assert_eq!(w.advance_refreshing(&w.a, &fake, &a).await.unwrap().stage, "done");
}

/// On the day of the deletion the creator's write of the escrow compares
/// with the server (seventh review, F13): an escrow gone from the host is
/// written again, not taken for there because the device wrote it once.
#[tokio::test]
async fn the_escrow_is_compared_with_the_server_on_the_day_of_the_deletion() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    w.a.sync().await;
    // The daily refresh names N, as on the app (the backend is Cloud);
    // then the escrow goes from the host.
    w.a.on(config::CLOUD_BACKEND).await;
    assert!(a.refresh(false).await.unwrap());
    w.a.on("folder").await;
    fake.drop_escrows();
    w.day_of_deletion(&w.a).await;
    assert_eq!(w.advance_refreshing(&w.a, &fake, &a).await.unwrap().stage, "done");
    assert_eq!(fake.escrows().len(), 1, "written again");
}

/// A device saw the root point to a vault made anew and could not move;
/// then the root names its own vault again (a switch taken back, D4). Its
/// next cycle finds its vault at the root, and it writes its escrow again
/// (seventh review, F5). Before, the word «pointed away» stayed for ever
/// and no escrow was written on that device.
#[tokio::test]
async fn a_root_that_names_the_vault_again_lets_the_escrow_be_written() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let root_before = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    let halt = |at: Halt| at == Halt::After(5);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    // B is to be confirmed: it sees the pointer and cannot move.
    config::register_sync_cloud_credentials(Arc::new(Module { pq: fake_pq(Stand::Unconfirmed(1)) }));
    assert!(w.b.cycle().await.is_err());
    assert_eq!(w.b.bound().await, w.old);
    let lock = veydan_lock::Lock::new(w.b.db().clone());
    let sources = crate::escrow::Sources { lock: &lock, db: w.b.db(), signer: &TestSigner, pq: None, api: None, notes: None };
    let params = veydan_recovery::RecoveryParams { k: 0, n: 0, generation: 0 };
    let refused = crate::escrow::gather(&sources, 1, params).await.expect_err("pointed away");
    assert!(refused.is(crate::escrow::words::VAULT_MOVED), "{refused}");
    // The root names the vault before again.
    std::fs::write(w.root().join(MANIFEST_KEY), &root_before).unwrap();
    config::register_sync_cloud_credentials(Arc::new(Module { pq: fake_pq(Stand::Secret(1, K1)) }));
    w.b.cycle().await.unwrap();
    assert_eq!(w.b.bound().await, w.old);
    let gathered = crate::escrow::gather(&sources, 1, params).await;
    assert!(!gathered.is_err_and(|e| e.is(crate::escrow::words::VAULT_MOVED)), "the escrow is written again");
}

/// A restore by key (the twelve words, a link) binds a vault whose mark a
/// join on silence left: the key came from the account, not from the
/// passphrase of before — the mark goes (seventh review, F6).
#[tokio::test]
async fn a_restore_by_key_wipes_the_mark() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let mark = serde_json::json!({ "vault_id": w.old, "manifest_sha256": "00", "refused": "vault_needs_confirm" });
    settings::set(w.b.db(), veydan_sync_host::config::PQ_UNVERIFIED_KEY, &mark.to_string()).await.unwrap();
    let binding = config::load_binding(w.b.db()).await.unwrap();
    let vmk = Vmk::from_base64(&binding.vmk_b64).unwrap();
    let engine = Engine::with_key(Box::new(LocalDir::new(w.root())), &vmk, &w.old, "restored");
    crate::restore::adopt_and_bind(&Host::States(&NoStates), &engine, &w.b.core, w.b.sync.registry(), &vmk)
        .await
        .unwrap();
    assert_eq!(settings::get(w.b.db(), veydan_sync_host::config::PQ_UNVERIFIED_KEY).await, None);
}

/// The twelve words and a device link after a re-creation (third review,
/// D1): the escrow and the blob name the vault before, the root points to
/// the vault made anew. The secret they brought vouches for it — it is
/// taken, its key comes from it and not from the vault before; without a
/// secret, or with another one, the device is to be confirmed. A device
/// that saw the pointer and cannot move writes no escrow naming the vault
/// before; one that moved names the new vault in the escrow it writes.
#[tokio::test]
async fn the_twelve_words_reach_the_vault_made_anew() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    let named = config::load_binding(w.b.db()).await.unwrap();
    let vmk = Vmk::from_base64(&named.vmk_b64).unwrap();
    let (root, old) = (w.root(), w.old.clone());
    // The signer of a restore is the one in memory over the nsec of the
    // escrow (fourth review, D1): the real one, not a fake.
    let take = |key: Option<VaultKey>| {
        let (root, old, vmk) = (root.clone(), old.clone(), vmk.clone());
        async move {
            let signer = crate::restore::MemorySigner::new(Zeroizing::new(NSEC)).expect("an nsec");
            let carried = key.as_ref().map(|k| (&signer as &dyn veydan_shell::seams::Signer, k));
            vault::take(Box::new(LocalDir::new(&root)), &vmk, &old, "restored", carried).await
        }
    };
    let before = w.objects();
    let refused = take(None).await.err().expect("no secret came");
    assert!(refused.is(vault::words::NEEDS_CONFIRM), "{refused}");
    let refused = take(Some(VaultKey { generation: 1, key: Zeroizing::new(K2) })).await.err().expect("another secret");
    assert!(refused.is(vault::words::NEEDS_CONFIRM), "{refused}");
    let took = take(Some(VaultKey { generation: 1, key: Zeroizing::new(K1) })).await.expect("the vault made anew");
    assert_eq!((took.vault_id.as_str(), took.ancestors.as_slice(), took.moves), (c.to_id.as_str(), std::slice::from_ref(&w.old), 1));
    assert_eq!(took.vmk.0.to_vec(), w.a.boxed.get(KEY_TO).await.unwrap().unwrap().to_vec());
    let read = took.engine.read_every_log().await.unwrap();
    assert_eq!(read.ops.iter().filter(|op| op.entity_type == "thing").count(), 4);
    assert_eq!(w.objects(), before, "a take writes nothing");

    // B sees the pointer and cannot move: no escrow names the vault before.
    config::register_sync_cloud_credentials(Arc::new(Module { pq: fake_pq(Stand::Unconfirmed(1)) }));
    assert!(w.b.cycle().await.is_err());
    assert_eq!(w.b.bound().await, w.old);
    let lock = veydan_lock::Lock::new(w.b.db().clone());
    let sources = crate::escrow::Sources { lock: &lock, db: w.b.db(), signer: &TestSigner, pq: None, api: None, notes: None };
    let refused = crate::escrow::gather(&sources, 1, veydan_recovery::RecoveryParams { k: 0, n: 0, generation: 0 }).await.expect_err("refused");
    assert!(refused.is(crate::escrow::words::VAULT_MOVED), "{refused}");
    // It moves: the escrow it writes names the vault made anew.
    config::register_sync_cloud_credentials(Arc::new(Module { pq: fake_pq(Stand::Secret(1, K1)) }));
    w.b.sync().await;
    assert_eq!(w.b.bound().await, c.to_id);
    let keys = crate::escrow::sync_keys(w.b.db()).await.unwrap().unwrap();
    assert_eq!(keys.vault_id, c.to_id);
    let gathered = crate::escrow::gather(&sources, 1, veydan_recovery::RecoveryParams { k: 0, n: 0, generation: 0 }).await;
    assert!(!gathered.is_err_and(|e| e.is(crate::escrow::words::VAULT_MOVED)));
}

/// Row 278 of §11 of internal/pq-plan.md (the live check of 2026-12-12):
/// the words in force, minutes after «Перешифровать сейф», answered
/// `vault_unreachable` once of three on clean devices. Step 3 of a restore
/// and of a link signs with the nsec in memory, and `vault::take` reads
/// again the manifest `locate` has just read: one request twice, within a
/// second. vstore takes each event once (`401 auth_replay`), and an event
/// the nsec in memory signed held nothing that changes within a second —
/// the second read was refused, and the vault was «out of reach»: in the
/// catalogue of a vault made anew nearly always, at the root whenever the
/// first read came back within its second. Here the way of the app
/// (`recovery::take_on_cloud`: the real storage of Veydan Cloud, the real
/// signer in memory) against a server that takes each event once: the
/// vault at the root; after the re-creation, with the escrow naming the
/// vault before (the device that keeps the words has not moved yet) and
/// naming the vault made anew (it moved and wrote its escrow again); and
/// after a cycle of the device that made it, in the new vault. The trusted
/// people dealt after it change the escrow alone, not this step.
#[tokio::test]
async fn the_words_take_the_vault_from_a_host_that_takes_each_signature_once() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let fake = crate::fake::Fake::start(0).await;
    fake.spend_events_once();
    // What the storage of the account holds, served by the host.
    let serve = |w: &World| {
        for key in fake.objects().into_keys() {
            fake.remove_object(&key);
        }
        for (key, bytes) in w.objects() {
            fake.put_object(&key, &bytes);
        }
    };
    let take = |vault_id: &str, vmk: &Vmk, key: Option<VaultKey>| {
        let (hosts, sync) = (vec![fake.vault_base()], veydan_recovery::SyncKeys::cloud(vault_id.to_string(), vmk.0));
        async move {
            let signer: Arc<dyn Signer> = Arc::new(crate::restore::MemorySigner::new(Zeroizing::new(NSEC)).expect("an nsec"));
            crate::recovery::take_on_cloud(&hosts, signer, &sync, key.as_ref(), "restored").await
        }
    };
    let things = |taken: crate::restore::Taken| async move {
        let read = taken.engine.read_every_log().await.unwrap();
        read.ops.iter().filter(|op| op.entity_type == "thing").count()
    };
    let named = config::load_binding(w.b.db()).await.unwrap();
    let vmk = Vmk::from_base64(&named.vmk_b64).unwrap();

    serve(&w);
    let taken = take(&w.old, &vmk, None).await.expect("the vault at the root");
    assert_eq!((taken.sync.vault_id.as_str(), taken.moves), (w.old.as_str(), 0));
    assert_eq!(things(taken).await, 4);

    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    let made = w.a.boxed.get(KEY_TO).await.unwrap().unwrap();
    let vmk_new = Vmk(<[u8; 32]>::try_from(made.as_slice()).unwrap());
    serve(&w);
    let k1 = || Some(VaultKey { generation: 1, key: Zeroizing::new(K1) });
    let taken = take(&w.old, &vmk, k1()).await.expect("the successor of the vault the escrow names");
    assert_eq!((taken.sync.vault_id.as_str(), taken.moves), (c.to_id.as_str(), 1));
    assert_eq!(things(taken).await, 4);
    let taken = take(&c.to_id, &vmk_new, None).await.expect("the vault made anew, in its catalogue");
    assert_eq!((taken.sync.vault_id.as_str(), taken.moves), (c.to_id.as_str(), 0));
    assert_eq!(things(taken).await, 4);

    // The device that made it moves in its cycles and writes there.
    w.a.run("INSERT INTO things (id, name) VALUES ('t-5', 'thing 5')").await;
    w.a.sync().await;
    assert_eq!(w.a.bound().await, c.to_id);
    serve(&w);
    let taken = take(&c.to_id, &vmk_new, None).await.expect("the vault made anew after a cycle");
    assert_eq!(things(taken).await, 5);
    let taken = take(&w.old, &vmk, k1()).await.expect("its successor after a cycle");
    assert_eq!((taken.sync.vault_id.as_str(), taken.moves), (c.to_id.as_str(), 1));
}

/// The walls of the plan and a closed lock pause the course and lose
/// nothing; a cancel takes the catalogue away and leaves the old vault as
/// it was. A start is refused, and writes nothing, on a server that does
/// not count catalogues, an account that takes no writes, pools more than
/// half full, a broken log and records of a kind nothing here knows.
#[tokio::test]
async fn a_move_pauses_on_quota_and_read_only() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let before = w.objects();

    let refusals: [(Server, &str); 4] = [
        (Server { layout: 0, ..ready() }, words::SERVER_NOT_READY),
        (Server { state: AccountState::Grace, ..ready() }, words::READ_ONLY),
        (Server { pools: vec![("files".into(), 51, 100)], ..ready() }, words::NO_ROOM),
        // Each pool has room for its copy, the shared storage has not:
        // 50 of the vault and 30 of media are there, 50 more do not fit.
        (Server { total: Some((80, 120)), ..ready() }, words::NO_ROOM),
    ];
    for (server, expected) in refusals {
        let refused = w.start_on(&w.a, &server, &every_kind, None).await.map_err(word).unwrap_err();
        assert!(refused.contains(expected), "{expected}: {refused}");
    }
    let refused = w.start_on(&w.a, &ready(), &|kind: &str| kind != "thing", None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::TYPES_UNKNOWN), "{refused}");
    assert!(w.a.course().await.is_none());
    assert_eq!(w.objects(), before, "a refused start writes nothing");

    // The pool is full: the course waits where it stands.
    *w.wall.lock().unwrap() = Some("quota");
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::MADE, Some(paused::QUOTA)), "{status:?}");
    assert_eq!(w.objects(), before);
    *w.wall.lock().unwrap() = Some("read_only");
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.paused.as_deref(), Some(paused::READ_ONLY));
    // Room again, half way, then the wall once more.
    *w.wall.lock().unwrap() = None;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.advance(&w.a, Some(&halt)).await.is_err());
    *w.wall.lock().unwrap() = Some("quota");
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::CARRYING, Some(paused::QUOTA)));
    let status = w.settle(&w.a).await;
    assert_eq!(status.course.as_ref().and_then(|m| m.paused.as_deref()), Some(paused::QUOTA));
    // The lock closes.
    w.a.boxed.close();
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.paused.as_deref(), Some(paused::LOCKED));

    // Cancelled: the catalogue goes, the old vault is what it was.
    *w.wall.lock().unwrap() = None;
    w.cancel(&w.a, false).await.unwrap();
    assert!(w.a.course().await.is_none());
    assert_eq!(w.objects(), before);
    let missing = w.cancel(&w.a, false).await.map_err(word).unwrap_err();
    assert!(missing.contains(words::NONE), "{missing}");
    w.a.sync().await;
    assert_eq!(w.a.bound().await, w.old);

    // A broken log refuses the start.
    let file = w
        .objects()
        .into_keys()
        .find(|k| k.starts_with("devices/") && k.contains("/log/"))
        .map(|k| w.root().join(k))
        .expect("a log in the vault");
    std::fs::write(&file, b"not a file of a log").unwrap();
    let a = Device::new(w.folder.path()).await;
    let binding = config::load_binding(w.a.db()).await.unwrap();
    veydan_sync_host::join::bind(
        a.db(),
        a.sync.registry(),
        &binding.vault_id,
        &Vmk::from_base64(&binding.vmk_b64).unwrap(),
    )
    .await
    .unwrap();
    let refused = w.start(&a, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::LOG_BROKEN), "{refused}");
    assert!(a.course().await.is_none());
}

/// A vault made anew is made anew again: the old one lives in a catalogue
/// now, the new origin names both vaults before it and counts two moves,
/// the devices follow the pointer once more and keep what they had not
/// sent, and the deletion takes the whole catalogue of the vault before,
/// never the pointer or the vault of now.
#[tokio::test]
async fn a_vault_made_anew_twice_names_both_before_it() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    assert_eq!((first.ancestors.clone(), first.moves), (Vec::<String>::new(), 0), "the vault before was born");
    w.finish(&first).await;
    assert!(w.settle(&w.a).await.closed);

    // The origin of the vault of now is taken away before the second
    // re-creation: the device names the vault before it all the same, from
    // what it accepted (third review, minors).
    std::fs::remove_file(w.root().join(catalogue_of(&first.catalogue)).join(origin::ORIGIN_KEY)).unwrap();
    w.b.run("UPDATE things SET name = 'four, by b' WHERE id = 't-4'").await;
    w.b.sync().await;
    // Not sent before the second switch.
    w.a.run("DELETE FROM things WHERE id = 't-3'").await;
    let status = w.start(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED, "{status:?}");
    let second = w.a.course().await.unwrap();
    assert_eq!(second.from_root, first.catalogue, "the vault before lives in a catalogue");
    assert_eq!((second.ancestors.clone(), second.moves), (vec![w.old.clone()], 1), "the vault before was made anew");
    w.finish(&second).await;
    // The origin of the vault of now, under the seal: both before it.
    let binding = config::load_binding(w.b.db()).await.unwrap();
    let storage = config::rooted(Box::new(LocalDir::new(w.root())), &second.catalogue).unwrap();
    let engine = Engine::with_key(storage, &Vmk::from_base64(&binding.vmk_b64).unwrap(), &binding.vault_id, "reader");
    let origin = engine.read_origin().await.unwrap().expect("an origin");
    assert_eq!((origin.kind.as_str(), origin.moves), (origin::kind::MOVED, 2));
    assert_eq!(origin.ancestors(), [first.to_id.clone(), w.old.clone()]);
    assert!(origin.seal.is_some());

    let expected = [("t-1", "thing 1"), ("t-2", "thing 2"), ("t-4", "four, by b")];
    assert_eq!(w.a.things().await, pairs(&expected));
    assert_eq!(w.b.things().await, pairs(&expected));
    let mut read = w.in_the_vault(&w.b).await;
    assert_eq!(read.remove("t-3"), Some(None), "the deletion went as a tombstone");
    assert_eq!(read, named(&expected));
    let status = w.settle(&w.b).await;
    assert!(status.closed && !status.old_left, "{status:?}");
}

/// `open_engine` through the module of the app (`sync::register`), the way
/// Space, notes and the messenger open the vault (sixth review, 3, 4, 10):
/// a vault without a mark opens before the messenger has started; with a
/// mark, a reader that is not the cycle goes by what is kept and asks the
/// relays nothing; a refusal kept is a refusal there too.
#[tokio::test]
async fn open_engine_goes_through_the_module_of_the_app() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let db = veydan_core::db::open(&dir.path().join("app.db"), &[veydan_core::SCHEMA, veydan_sync_host::SCHEMA])
        .await
        .unwrap();
    let key = Vmk([7; 32]).to_base64();
    for (name, value) in [
        ("sync_backend", config::CLOUD_BACKEND),
        (config::CLOUD_HOSTS_KEY, r#"["http://127.0.0.1:9"]"#),
        ("sync_vault_id", "marked"),
        ("sync_vault_key", key.as_str()),
    ] {
        settings::set(&db, name, value).await.unwrap();
    }
    let app = tauri::test::mock_app();
    app.manage(Core::new(db.clone(), dir.path().to_owned(), Directory::default()));
    crate::sync::register(app.handle());
    let core = app.state::<Core>();
    veydan_sync_host::open_engine(&core).await.expect("no mark: no messenger is needed");

    let pq = Arc::new(fake_pq(Stand::None));
    pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
    pq.look_fails.store(true, Ordering::SeqCst);
    veydan_shell::provide::<dyn Signer, _, _>(app.handle(), Arc::new(TestSigner));
    veydan_shell::provide::<dyn PqAccount, _, _>(app.handle(), pq.clone());
    let mark = serde_json::json!({ "vault_id": "marked", "manifest_sha256": "00" });
    settings::set_json(&db, config::PQ_UNVERIFIED_KEY, &mark).await.unwrap();
    veydan_sync_host::open_engine(&core).await.expect("goes by what is kept");
    assert_eq!(pq.asked().1, 0, "a reader that is not the cycle asks the relays nothing");
    let refused = serde_json::json!({ "vault_id": "marked", "manifest_sha256": "00", "refused": "vault_needs_confirm" });
    settings::set_json(&db, config::PQ_UNVERIFIED_KEY, &refused).await.unwrap();
    let refusal = veydan_sync_host::open_engine(&core).await.err().expect("refused");
    assert!(refusal.to_string().contains("vault_needs_confirm"), "{refusal}");
    db.close().await;
}

// ── Fifteenth review ────────────────────────────────────────────────────────

/// What a step that ended under another account answers: the course is
/// gone, the status tells `left`, nothing of either storage changed.
async fn ended_left(w: &World, other: &Path, before: (BTreeMap<String, Vec<u8>>, BTreeMap<String, Vec<u8>>)) {
    let status = w.advance(&w.a, None).await.expect("an end, not a failure");
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::LEFT)), "{status:?}");
    assert!(w.a.course().await.is_none());
    assert_eq!(tree(other), before.1, "nothing of the other account's storage is written or deleted");
    assert_eq!(w.objects(), before.0, "the storage of the account is not touched");
}

/// L2-1, `made`: the identity is switched before the catalogue was made.
/// Before, step 2 wrote the manifest and the origin of the vault made anew
/// into the root of the other account.
#[tokio::test]
async fn a_course_made_under_another_account_now_ends_and_writes_nothing() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(1);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    assert_eq!(w.a.course().await.unwrap().stage, stage::MADE);
    let other = tempfile::tempdir().unwrap();
    w.switch_identity(other.path()).await;
    let before = (w.objects(), tree(other.path()));
    ended_left(&w, other.path(), before).await;
}

/// L2-1, `switched`: before, the course found no manifest of `N` in the
/// other account's root and ended `superseded`, the old vault of the
/// account left for good without a word of why.
#[tokio::test]
async fn a_switched_course_under_another_account_ends_left() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    let other = tempfile::tempdir().unwrap();
    w.switch_identity(other.path()).await;
    let before = (w.objects(), tree(other.path()));
    ended_left(&w, other.path(), before).await;
}

/// L2-1, `deleting`: before, step 9 ran against the other account's root,
/// whose manifest does not name the old vault, and deleted its logs,
/// blobs, large files, origin and names.
#[tokio::test]
async fn a_deletion_under_another_account_deletes_nothing_of_it() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.a.db()).await.unwrap();
    let other = tempfile::tempdir().unwrap();
    w.switch_identity(other.path()).await;
    // The other account's vault has objects step 9 would take.
    std::fs::create_dir_all(other.path().join("devices/x")).unwrap();
    std::fs::write(other.path().join("devices/x/log-1"), b"a row of the other account").unwrap();
    let before = (w.objects(), tree(other.path()));
    ended_left(&w, other.path(), before).await;
    // The next step finds no course: nothing is left to run.
    let status = w.advance(&w.a, None).await.map_err(word).unwrap_err();
    assert!(status.contains(words::NONE), "{status}");
}

/// L2-1, the same key: the account is deleted, the same npub activated
/// again, the device leaves and makes a vault anew in the empty storage
/// within the hour. The course of before is of no vault of this device
/// now: it ends `left`, and nothing of the new vault goes. Before, step 9
/// deleted its logs: its root does not name the old vault.
#[tokio::test]
async fn a_course_of_a_vault_left_ends_when_the_same_key_makes_another() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.a.db()).await.unwrap();
    // The storage of the account deleted with it; activated again, empty.
    for entry in std::fs::read_dir(w.root()).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => std::fs::remove_dir_all(&path).unwrap(),
            false => std::fs::remove_file(&path).unwrap(),
        }
    }
    veydan_sync_host::join::leave(w.a.db(), w.a.sync.registry()).await.unwrap();
    settings::set(w.a.db(), "sync_enabled", "1").await.unwrap();
    let make = vault::new_vault(&w.a.sources()).await.unwrap();
    let device = config::device_id(w.a.db()).await.unwrap();
    let (engine, vmk) = Engine::create_with(Box::new(LocalDir::new(w.root())), &device, make).await.unwrap();
    let fresh = engine.vault_id().to_string();
    veydan_sync_host::join::bind(w.a.db(), w.a.sync.registry(), &fresh, &vmk).await.unwrap();
    w.a.run("INSERT INTO things (id, name) VALUES ('t-new', 'a thing of the new vault')").await;
    w.a.sync().await;
    assert!(w.objects().keys().any(|k| k.starts_with("devices/")), "the new vault has logs");
    let before = w.objects();
    let status = w.advance(&w.a, None).await.expect("an end, not a failure");
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::LEFT)), "{status:?}");
    assert_eq!(w.objects(), before, "nothing of the new vault goes");
    assert_eq!(w.root_names().await, fresh);
}

/// L2-1 (b), step 9 is positive: a root that names a third catalogue —
/// neither the vault made anew nor one made from it — deletes nothing, in
/// `switched` as in `deleting`. Before, any root that did not name the old
/// vault let it go.
#[tokio::test]
async fn a_root_that_names_a_third_catalogue_deletes_nothing() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    let pointer = std::fs::read(w.root().join(MANIFEST_KEY)).unwrap();
    let third = Manifest::new_vault_id();
    let to_third = String::from_utf8(pointer.clone()).unwrap().replace(&c.catalogue, &third);
    std::fs::write(w.root().join(MANIFEST_KEY), to_third).unwrap();
    assert_eq!(w.root_names().await, third);
    let before = w.old_objects();
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::OFFLINE)), "{status:?}");
    whole(&before, &w.old_objects(), "switched: nothing of the old vault goes");
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.a.db()).await.unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::DELETING, Some(paused::OFFLINE)), "{status:?}");
    whole(&before, &w.old_objects(), "deleting: nothing of the old vault goes");
    // The root names the vault made anew again: the deletion goes.
    std::fs::write(w.root().join(MANIFEST_KEY), &pointer).unwrap();
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, "done");
    assert!(w.old_objects().is_empty());
}

/// L2-2: a reset of the lock erased the keys of the course from the box.
/// A pause with the way out `cancel`, not a failure every hour; the cancel
/// takes the catalogue before the switch and, after it, forgets the
/// course with the old vault left where it lies. Before: a bare failure,
/// and a cancel after the switch refused.
#[tokio::test]
async fn keys_lost_from_the_box_are_a_pause_with_a_way_out() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    // Before the switch.
    let halt = |at: Halt| at == Halt::After(1);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    w.a.boxed.delete(KEY_FROM).await.unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause, not a failure");
    assert_eq!(status.paused.as_deref(), Some(paused::KEYS_LOST), "{status:?}");
    assert_eq!(status.way_out.as_deref(), Some(way_out::CANCEL));
    w.cancel(&w.a, false).await.unwrap();
    assert!(w.a.course().await.is_none());
    assert!(w.catalogues().is_empty(), "the catalogue went");
    assert_eq!(w.root_names().await, w.old);

    // After the switch.
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    w.a.boxed.delete(KEY_TO).await.unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause, not a failure");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::KEYS_LOST)), "{status:?}");
    assert_eq!(status.way_out.as_deref(), Some(way_out::CANCEL));
    let before = w.objects();
    w.cancel(&w.a, false).await.unwrap();
    assert!(w.a.course().await.is_none());
    assert_eq!(w.objects(), before, "nothing of either vault goes");
    assert_eq!(w.root_names().await, c.catalogue);
}

/// L2-3: `not_verified` and what the check found stay told until a check
/// passes, also by the passes between the daily tries. Before, a pass
/// with no tail due cleared them within the hour.
#[tokio::test]
async fn not_verified_stays_told_until_a_check_passes() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    // The logs of the vault made anew lost: the new vault does not hold
    // every row of the old one.
    let logs = w.root().join(format!("{}/devices", catalogue_of(&c.catalogue)));
    let lost = tree(&logs);
    assert!(!lost.is_empty(), "logs in the new vault");
    std::fs::remove_dir_all(&logs).unwrap();
    w.day_of_deletion(&w.a).await;
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::NOT_VERIFIED), "{status:?}");
    let why = status.why.clone().expect("what the check found");
    // The next pass, no tail due.
    let status = w.advance(&w.a, None).await.expect("a pass");
    assert_eq!(status.stage, stage::SWITCHED);
    assert_eq!(status.paused.as_deref(), Some(paused::NOT_VERIFIED), "{status:?}");
    assert_eq!(status.why.as_deref(), Some(why.as_str()));
    // The logs are back, the next try passes: the deletion goes.
    for (key, bytes) in &lost {
        let path = logs.join(key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    sqlx::query("UPDATE cloud_vault_move SET tail_at = 0").execute(w.a.db()).await.unwrap();
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, "done");
}

/// L2-4: the flag of a course elsewhere, set by the pause before the
/// switch, goes once this course passes the check and switches. Before, it
/// stayed for good: the status told a course elsewhere that was gone.
#[tokio::test]
async fn the_flag_of_a_course_elsewhere_goes_when_this_one_switches() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let c = w.a.course().await.unwrap();
    // A catalogue of another device's course appears before the switch.
    let manifest = std::fs::read(w.root().join(format!("{}/{MANIFEST_KEY}", catalogue_of(&c.catalogue)))).unwrap();
    let foreign = w.root().join(catalogue_of(&Manifest::new_vault_id()));
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join(MANIFEST_KEY), &manifest).unwrap();
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ELSEWHERE), "{status:?}");
    assert!(status.elsewhere);
    // Cancelled there: this course goes on and switches.
    std::fs::remove_dir_all(&foreign).unwrap();
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    assert!(!status.elsewhere, "{status:?}");
}

// ── Rows 116, 117, 132 and 151 of §11 of internal/pq-plan.md ────────────────

impl World {
    /// Another account with a vault of its own in `root`; the identity of
    /// `a` is not replaced yet.
    async fn other_account(&self, root: &Path) {
        Engine::create(Box::new(LocalDir::new(root)), "the passphrase of the other account", "device-x")
            .await
            .unwrap();
        self.roots.lock().unwrap().insert(other_npub(), root.to_path_buf());
    }

    /// The identity of `a` becomes the other account right before the
    /// first request of the storage that `at` names is signed: inside a
    /// step, after every check of the step passed under the account of the
    /// course.
    fn replace_identity_before(&self, at: impl Fn(&str, &str) -> bool + Send + Sync + 'static) {
        let other = self.a.who.other.clone();
        let before: Before = Arc::new(move |method, key| {
            if at(method, key) {
                other.store(true, Ordering::SeqCst);
            }
        });
        *self.before.lock().unwrap() = Some(before);
    }
}

/// Row 116: the identity is replaced between the checks of the step and
/// the one write of the switch (the storage signs every try of a request
/// anew, and one request is tried for half a minute). The storage of the
/// course signs only as the account that began it: the pointer is written
/// nowhere, the course ends `left`. Before, the write was signed by the
/// other account's key and the pointer replaced the manifest of its vault.
#[tokio::test]
async fn an_identity_replaced_before_the_pointer_is_written_writes_nothing_as_the_other_account() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let other = tempfile::tempdir().unwrap();
    w.other_account(other.path()).await;
    let before = tree(other.path());
    w.replace_identity_before(|method, key| method == "PUT" && key == MANIFEST_KEY);
    let status = w.advance(&w.a, None).await.expect("an end, not a failure");
    assert!(w.a.who.other.load(Ordering::SeqCst), "the pointer was reached");
    assert_eq!(tree(other.path()), before, "nothing of the other account's storage is written");
    assert_eq!(w.root_names().await, w.old, "the root of the account was not switched");
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::LEFT)), "{status:?}");
    assert!(w.a.course().await.is_none());
}

/// Row 132: the deletion of the old vault lists and deletes for minutes on
/// a big vault, and the identity is replaced after its checks passed. No
/// request of it is signed as the other account: nothing of that account's
/// storage is listed or deleted. Before, the logs of the other account
/// were listed and deleted with its own key.
#[tokio::test]
async fn an_identity_replaced_inside_the_deletion_deletes_nothing_of_the_other_account() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.a.db()).await.unwrap();
    let other = tempfile::tempdir().unwrap();
    w.other_account(other.path()).await;
    std::fs::create_dir_all(other.path().join("devices/x")).unwrap();
    std::fs::write(other.path().join("devices/x/log-1"), b"a row of the other account").unwrap();
    let before = (w.objects(), tree(other.path()));
    w.replace_identity_before(|method, key| method == "GET" && key == "devices/");
    let status = w.advance(&w.a, None).await.expect("an end, not a failure");
    assert!(w.a.who.other.load(Ordering::SeqCst), "the deletion was reached");
    assert_eq!(tree(other.path()), before.1, "nothing of the other account's storage is deleted");
    // The claim of the deletion was put before, under the account (RE-2).
    let unclaimed =
        |objects: BTreeMap<String, Vec<u8>>| -> BTreeMap<String, Vec<u8>> { objects.into_iter().filter(|(k, _)| !k.ends_with(veydan_sync::old::CLAIM_KEY)).collect() };
    assert_eq!(unclaimed(w.objects()), unclaimed(before.0), "nothing of the account's storage went under the other key");
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::LEFT)), "{status:?}");
}

/// Row 151: the lock closes. The key of the identity signs nothing, so the
/// first request of the storage is refused before the box of the course is
/// read: the pause is `locked`, which goes by itself when the lock opens —
/// not `offline`. Before, the refusal of the signer was a failure of the
/// network.
#[tokio::test]
async fn a_closed_lock_that_stops_the_signer_pauses_locked() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    // The lock of the app closes both: the key of the identity and the box.
    w.a.who.locked.store(true, Ordering::SeqCst);
    w.a.boxed.close();
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::CARRYING, Some(paused::LOCKED)), "{status:?}");
    // The same at every stage the storage is asked first: after the switch.
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.who.locked.store(true, Ordering::SeqCst);
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::LOCKED)), "{status:?}");
    w.a.who.locked.store(false, Ordering::SeqCst);
    let status = w.advance(&w.a, None).await.expect("goes on");
    assert_eq!(status.paused, None, "{status:?}");
}

/// Row 117 (the owner's word, 2026-12-06): the key of the identity is
/// deleted. Nothing can be signed, so nothing is written or deleted: the
/// course is kept and pauses `no_identity`, a cancel is refused with the
/// same word, and once the key of the account is entered again the course
/// goes on to its switch. Before, the course ended `left` at once and the
/// old vault stayed beside the new one for good.
#[tokio::test]
async fn a_device_without_its_key_keeps_the_course_until_the_key_is_back() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let c = w.a.course().await.unwrap();
    let before = w.objects();
    w.a.who.absent.store(true, Ordering::SeqCst);
    let status = w.advance(&w.a, None).await.expect("a pause, not an end");
    assert_eq!(
        (status.stage.as_str(), status.paused.as_deref(), status.ended.as_deref()),
        (stage::CARRYING, Some(paused::NO_IDENTITY), None),
        "{status:?}"
    );
    assert_eq!(w.a.course().await.map(|c| c.to_id), Some(c.to_id.clone()), "the course is kept");
    assert_eq!(w.objects(), before, "nothing is written without a key");
    let refused = w.cancel(&w.a, false).await.map_err(word).unwrap_err();
    assert!(refused.contains("vault_no_identity"), "{refused}");
    assert!(w.a.course().await.is_some());
    // The same key again: the course goes on.
    w.a.who.absent.store(false, Ordering::SeqCst);
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, None), "{status:?}");
    w.finish(&c).await;
}

/// Row 117, after the switch and with another key in the end: the pause
/// keeps both vaults and the course; the key of another account then ends
/// it `left` as before (fifteenth review, L2-1).
#[tokio::test]
async fn a_course_paused_without_a_key_ends_left_under_another_account() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    let old = w.old_objects();
    w.a.who.absent.store(true, Ordering::SeqCst);
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, Some(paused::NO_IDENTITY)), "{status:?}");
    whole(&old, &w.old_objects(), "nothing of the old vault goes without a key");
    let other = tempfile::tempdir().unwrap();
    w.a.who.absent.store(false, Ordering::SeqCst);
    w.switch_identity(other.path()).await;
    let before = (w.objects(), tree(other.path()));
    ended_left(&w, other.path(), before).await;
}

/// Row 116: the creator moved on to `N2`, so `N` stays among the vaults it
/// knows to have a successor for good; then it left the sync and made a
/// vault of its own in a storage emptied. That vault is of no line of the
/// course: the course ends `left`. Before, any binding passed once `N` had
/// a successor, and the course went on against the new vault (and ended
/// `superseded`, as if its vault had been made anew in turn).
#[tokio::test]
async fn a_creator_beyond_the_vault_made_anew_that_left_ends_its_course_left() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    assert_eq!(w.a.bound().await, second.to_id, "the creator of N moved on to N2");
    assert!(config::load_past(w.a.db()).await.superseded.contains(&first.to_id));
    // The storage of the account emptied; the device leaves and makes a
    // vault of its own.
    for entry in std::fs::read_dir(w.root()).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => std::fs::remove_dir_all(&path).unwrap(),
            false => std::fs::remove_file(&path).unwrap(),
        }
    }
    veydan_sync_host::join::leave(w.a.db(), w.a.sync.registry()).await.unwrap();
    settings::set(w.a.db(), "sync_enabled", "1").await.unwrap();
    let make = vault::new_vault(&w.a.sources()).await.unwrap();
    let device = config::device_id(w.a.db()).await.unwrap();
    let (engine, vmk) = Engine::create_with(Box::new(LocalDir::new(w.root())), &device, make).await.unwrap();
    let fresh = engine.vault_id().to_string();
    veydan_sync_host::join::bind(w.a.db(), w.a.sync.registry(), &fresh, &vmk).await.unwrap();
    let before = w.objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance(&w.a, None).await.expect("an end, not a failure");
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::LEFT)), "{status:?}");
    assert_eq!(w.objects(), before, "nothing of the new vault goes");
}

/// The messenger's way to the hosts of `storage[]`: it keeps what was sent
/// and answers `404`, as vstore does for an object that is not there.
#[derive(Default)]
struct Way {
    sent: Mutex<Vec<veydan_shell::seams::HttpRequest>>,
}

impl veydan_shell::seams::VaultHosts for Way {
    fn storage_hosts(&self) -> veydan_shell::seams::SeamFuture<'_, Vec<veydan_shell::seams::StorageHost>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn send(
        &self,
        request: veydan_shell::seams::HttpRequest,
    ) -> veydan_shell::seams::SeamFuture<'_, veydan_shell::seams::HttpResponse> {
        self.sent.lock().unwrap().push(request);
        Box::pin(async {
            Ok(veydan_shell::seams::HttpResponse {
                status: 404,
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"error":{"code":"not_found","message":"no"}}"#.to_vec(),
            })
        })
    }
}

/// Rows 116 and 132, the wiring of the app: the ground of a course
/// (`with_ground`, which the commands and the hourly pass stand on) opens
/// the storage of Veydan Cloud — the real `CloudStorage`, by the
/// messenger's way — so that it signs only as the account asked for. Once
/// the identity of the device is another key, a request is refused before
/// it is sent. Before, the ground built the storage of the cycles, which
/// signs as whoever the identity is, and the request went out under the
/// other account's key.
#[tokio::test]
async fn the_ground_of_the_app_opens_a_storage_that_signs_only_as_the_account() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let schemas = [veydan_core::SCHEMA, veydan_sync_host::SCHEMA, SCHEMA];
    let db = veydan_core::db::open(&dir.path().join("app.db"), &schemas).await.unwrap();
    for (name, value) in
        [("sync_backend", config::CLOUD_BACKEND), (config::CLOUD_HOSTS_KEY, r#"["https://vault.test/vault"]"#)]
    {
        settings::set(&db, name, value).await.unwrap();
    }
    let app = tauri::test::mock_app();
    app.manage(Core::new(db.clone(), dir.path().to_owned(), Directory::default()));
    crate::sync::register(app.handle());
    let (who, way) = (Who::default(), Arc::new(Way::default()));
    veydan_shell::provide::<dyn Signer, _, _>(app.handle(), Arc::new(who.clone()));
    veydan_shell::provide::<dyn veydan_shell::seams::VaultHosts, _, _>(app.handle(), way.clone());
    veydan_shell::provide::<dyn LockBox, _, _>(app.handle(), Arc::new(MemoryBox::default()));
    let account = TestSigner.pubkey().await.unwrap();
    let read = || async {
        let account = account.clone();
        with_ground(app.handle(), move |g| {
            Box::pin(async move {
                let storage = (g.open)(&account)?;
                Ok(storage.get(MANIFEST_KEY).await)
            })
        })
        .await
        .expect("the ground")
    };
    assert!(matches!(read().await, Ok(None)), "the account of the course reads its storage");
    assert_eq!(way.sent.lock().unwrap().len(), 1);
    // The identity is replaced by the key of another account.
    who.other.store(true, Ordering::SeqCst);
    match read().await {
        Err(e) => assert!(crate::sync::says(&e, crate::sync::OTHER_ACCOUNT), "{e}"),
        Ok(got) => panic!("signed as another account: {got:?}"),
    }
    assert_eq!(way.sent.lock().unwrap().len(), 1, "nothing is sent under the other key");
    db.close().await;
}

impl World {
    /// A catalogue in `root` no device of this world made: a course of
    /// another device, as a start and a cancel see it.
    fn foreign_catalogue(root: &Path) -> PathBuf {
        let manifest = std::fs::read(root.join(MANIFEST_KEY)).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        let id = Manifest::new_vault_id();
        manifest["vault_id"] = serde_json::json!(id);
        let foreign = root.join(catalogue_of(&id));
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join(MANIFEST_KEY), serde_json::to_vec(&manifest).unwrap()).unwrap();
        foreign
    }

    /// The look of the vault of `d` over the storage of the account its
    /// identity is now.
    async fn settle_as_now(&self, d: &Device) -> VaultStatus {
        let npub = d.who.pubkey().await.unwrap();
        let root = self.roots.lock().unwrap().get(&npub).cloned().unwrap_or_else(|| self.root());
        d.on(config::CLOUD_BACKEND).await;
        let out = vault::settle(&d.sources(), || Ok(Box::new(LocalDir::new(&root)) as Box<dyn Storage>)).await;
        d.on("folder").await;
        out.unwrap()
    }
}

/// Row 116, «cancel on another device» with no course here: the binding
/// and the line this device knows outlive a change of the identity. Under
/// another account they were read against the root of that account, and
/// the catalogue of a re-creation that account runs — of no vault this
/// device knows — was taken away. Now the root must name the vault of the
/// binding, as a start asks.
#[tokio::test]
async fn a_cancel_elsewhere_under_another_account_takes_nothing_of_it() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let other = tempfile::tempdir().unwrap();
    w.switch_identity(other.path()).await;
    World::foreign_catalogue(other.path());
    let before = (w.objects(), tree(other.path()));
    let refused = w.cancel(&w.a, true).await.map_err(word).expect_err("the root is of another vault");
    assert!(refused.contains(&SyncError::VaultMismatch.to_string()), "{refused}");
    assert_eq!(tree(other.path()), before.1, "the catalogue of the other account stays");
    assert_eq!(w.objects(), before.0);
}

/// Row 116: the flag of a re-creation met on another device and what was
/// noted of the trusted people are of the account they were read under.
/// After another key is entered on the same data file the look of the
/// vault forgets them. Before, the flag stayed and was even confirmed by
/// a catalogue in the other account's root, and the status offered to
/// cancel «that one».
#[tokio::test]
async fn a_look_under_another_account_forgets_the_flag_and_the_trusted_people() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    World::foreign_catalogue(&w.root());
    let refused = w.start(&w.a, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::ELSEWHERE), "{refused}");
    vault::note_trusted(w.a.db(), Some(true)).await;
    let status = w.settle_as_now(&w.a).await;
    assert!(status.course.as_ref().is_some_and(|c| c.elsewhere), "{status:?}");
    assert_eq!(settings::get(w.a.db(), "cloud_vault_trusted").await.as_deref(), Some("1"));

    // The key is deleted: nothing is forgotten, the same key may be back.
    w.a.who.absent.store(true, Ordering::SeqCst);
    let root = w.root();
    let _ = vault::settle(&w.a.sources(), || Ok(Box::new(LocalDir::new(&root)) as Box<dyn Storage>)).await;
    assert!(elsewhere_flagged(w.a.db()).await);
    assert_eq!(settings::get(w.a.db(), "cloud_vault_trusted").await.as_deref(), Some("1"));
    w.a.who.absent.store(false, Ordering::SeqCst);
    let status = w.settle_as_now(&w.a).await;
    assert!(status.course.as_ref().is_some_and(|c| c.elsewhere), "the same key is back: {status:?}");

    // Another key is entered; its account runs a re-creation of its own.
    let other = tempfile::tempdir().unwrap();
    w.switch_identity(other.path()).await;
    World::foreign_catalogue(other.path());
    let status = w.settle_as_now(&w.a).await;
    assert!(status.course.is_none(), "{:?}", status.course);
    assert!(!elsewhere_flagged(w.a.db()).await);
    assert_eq!(settings::get(w.a.db(), "cloud_vault_trusted").await, None);
}

/// Row 116, `cloud_vault_trusted` over the app: the box keeps the account
/// of the identity before until the server answers, and the look of the
/// vault (`settle_app`, which every wake-up of the module calls) noted
/// its trusted people for whoever the identity was. Only the account of
/// the identity in use is read (`account::load_mine`).
#[tokio::test]
async fn the_look_of_the_app_notes_the_trusted_people_of_its_own_account_only() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let schemas = [veydan_core::SCHEMA, veydan_sync_host::SCHEMA, SCHEMA];
    let db = veydan_core::db::open(&dir.path().join("app.db"), &schemas).await.unwrap();
    let app = tauri::test::mock_app();
    app.manage(Core::new(db.clone(), dir.path().to_owned(), Directory::default()));
    let (who, boxed) = (Who::default(), Arc::new(MemoryBox::default()));
    veydan_shell::provide::<dyn Signer, _, _>(app.handle(), Arc::new(who.clone()));
    veydan_shell::provide::<dyn LockBox, _, _>(app.handle(), boxed.clone());
    let kept: crate::account::KeptAccount = serde_json::from_value(serde_json::json!({
        "v": 1, "npub": TestSigner.pubkey().await.unwrap(), "state": "paid", "plan": "plus",
        "until": null, "grace_until": null, "usage": null, "last_seen_at": null,
        "refreshed_at": 1, "trusted": true,
    }))
    .unwrap();
    crate::account::write(boxed.as_ref(), &kept).await.unwrap();

    // Another key is in use at the first look: nothing of the account
    // kept is noted.
    who.other.store(true, Ordering::SeqCst);
    vault::settle_app(app.handle()).await.unwrap();
    assert_eq!(settings::get(&db, "cloud_vault_trusted").await, None, "of another account");
    // Its own account.
    who.other.store(false, Ordering::SeqCst);
    vault::settle_app(app.handle()).await.unwrap();
    assert_eq!(settings::get(&db, "cloud_vault_trusted").await.as_deref(), Some("1"));
    db.close().await;
}

/// Row 149 of §11: the shared storage of the plan (`storage.total_bytes`),
/// as the host answers it in `GET /vault/v1/usage`, reaches the checks of a
/// start. Each pool has room for a second copy, the vault and the media of
/// chats together have not: the start is refused `vault_no_room` and
/// writes nothing. Before, only the pools were read, the course began and
/// paused `quota` in the middle of the carry, at the wall of the total.
#[tokio::test]
async fn a_start_counts_the_second_copy_against_the_shared_storage_of_the_plan() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let before = w.objects();
    let usage = |total: serde_json::Value| -> Usage {
        serde_json::from_value(serde_json::json!({
            "as_of": 1, "host": "vault.test", "plan": "plus", "state": "paid", "until": null,
            "table_serial": 1, "max_object_bytes": 1000, "reconciled_at": null, "layout": 2,
            "pools": {
                "text": { "used": 10, "limit": 100, "objects": 1 },
                "files": { "used": 40, "limit": 100, "objects": 1 },
            },
            "media": { "used": 30, "limit": null, "known": true },
            "total": total,
        }))
        .expect("the answer of the host")
    };
    // 80 of 120 are taken; the copy of the vault is 50 more.
    let full = Server::of(&usage(serde_json::json!({ "used": 80, "limit": 120 })));
    assert_eq!(full.total, Some((80, 120)));
    let refused = w.start_on(&w.a, &full, &every_kind, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::NO_ROOM), "{refused}");
    assert!(w.a.course().await.is_none());
    assert_eq!(w.objects(), before, "a refused start writes nothing");
    // A plan without a shared storage is weighed by its pools alone, and
    // one whose total has room for the copy starts.
    assert_eq!(Server::of(&usage(serde_json::json!({ "used": 80, "limit": null }))).total, None);
    let room = Server::of(&usage(serde_json::json!({ "used": 80, "limit": 130 })));
    assert_eq!(w.start_on(&w.a, &room, &every_kind, None).await.unwrap().stage, stage::SWITCHED);
}

/// What the storage of the app answers when the messenger refuses to sign
/// a request (`sync::sync_error`, over the real `CloudStorage` the ground
/// of a course opens), and what a course makes of it. `storage` — the
/// messenger cannot read the key it keeps (the secret is missing, or is
/// not of the identity): a failure of this device, `Disk`, which no
/// network that is back mends. A course pauses `key_unreadable`, the word
/// kept in its row, nothing written, and goes on when the key reads
/// again. Before the first round it was `Auth` and the course paused
/// `offline` for good on a device that is online; before the second it
/// stopped with an error that told the status nothing and wiped the word
/// that stood there (M4). `locked` and `no_identity` are the pauses of
/// rows 151 and 117, the messenger not started is `offline`, a broken
/// signature stays `Crypto` — an error, which leaves the word of the row
/// where it stood.
#[tokio::test]
async fn a_refusal_of_the_signer_is_told_by_its_code() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let schemas = [veydan_core::SCHEMA, veydan_sync_host::SCHEMA, SCHEMA];
    let db = veydan_core::db::open(&dir.path().join("app.db"), &schemas).await.unwrap();
    for (name, value) in
        [("sync_backend", config::CLOUD_BACKEND), (config::CLOUD_HOSTS_KEY, r#"["https://vault.test/vault"]"#)]
    {
        settings::set(&db, name, value).await.unwrap();
    }
    let app = tauri::test::mock_app();
    app.manage(Core::new(db.clone(), dir.path().to_owned(), Directory::default()));
    crate::sync::register(app.handle());
    let (who, way) = (Who::default(), Arc::new(Way::default()));
    veydan_shell::provide::<dyn Signer, _, _>(app.handle(), Arc::new(who.clone()));
    veydan_shell::provide::<dyn veydan_shell::seams::VaultHosts, _, _>(app.handle(), way.clone());
    veydan_shell::provide::<dyn LockBox, _, _>(app.handle(), Arc::new(MemoryBox::default()));
    let account = TestSigner.pubkey().await.unwrap();
    let read = || async {
        let account = account.clone();
        with_ground(app.handle(), move |g| {
            Box::pin(async move {
                let storage = (g.open)(&account)?;
                Ok(storage.get(MANIFEST_KEY).await)
            })
        })
        .await
        .expect("the ground")
    };
    for word in [code::STORAGE, code::LOCKED, code::NO_IDENTITY, code::MESSENGER_STOPPED, code::CRYPTO] {
        *who.refuses.lock().unwrap() = Some(word);
        let e = read().await.expect_err(word);
        assert!(crate::sync::says(&e, word), "{word}: {e}");
        let stop = of_storage(e);
        match (word, &stop) {
            (code::STORAGE, Stop::Pause(paused::KEY_UNREADABLE, _)) => {}
            (code::LOCKED, Stop::Pause(paused::LOCKED, _)) => {}
            (code::NO_IDENTITY, Stop::Pause(paused::NO_IDENTITY, _)) => {}
            (code::MESSENGER_STOPPED, Stop::Pause(paused::OFFLINE, _)) => {}
            (code::CRYPTO, Stop::Error(e)) if !local(e) => {}
            _ => panic!("{word}: {}", stop_error(stop)),
        }
    }
    assert!(way.sent.lock().unwrap().is_empty(), "nothing is sent unsigned");
    let stored = veydan_sync::SyncError::Disk(format!("{}: the secret of the identity is missing", code::STORAGE));
    assert!(!veydan_sync::engine::is_broken(&stored), "it says nothing of the object asked for");
    db.close().await;

    // The same from the key of the identity asked for itself.
    for (word, pause) in [
        (code::STORAGE, paused::KEY_UNREADABLE),
        (code::LOCKED, paused::LOCKED),
        (code::NO_IDENTITY, paused::NO_IDENTITY),
        (code::MESSENGER_STOPPED, paused::OFFLINE),
    ] {
        assert!(matches!(of_signer(CloudError::new(word, "")), Stop::Pause(said, _) if said == pause), "{word}");
    }

    // A course: the key cannot be read at the switch, then after it.
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let before = (w.a.course().await.unwrap(), w.objects());
    *w.a.who.refuses.lock().unwrap() = Some(code::STORAGE);
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::KEY_UNREADABLE), "{status:?}");
    let c = w.a.course().await.unwrap();
    assert_eq!((c.stage.as_str(), c.paused.as_str()), (before.0.stage.as_str(), paused::KEY_UNREADABLE));
    assert_eq!(w.objects(), before.1, "nothing is written");
    // The key reads again: the course goes on to its switch.
    *w.a.who.refuses.lock().unwrap() = None;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, None));
    w.a.sync().await;
    w.day_of_deletion(&w.a).await;
    let before = w.objects();
    *w.a.who.refuses.lock().unwrap() = Some(code::STORAGE);
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::KEY_UNREADABLE), "{status:?}");
    assert_eq!(w.a.course().await.unwrap().paused, paused::KEY_UNREADABLE);
    assert_eq!(w.objects(), before, "nothing of the old vault is deleted");

    // A pass that stops on an error before anything went on leaves the
    // word that stood in the row: before, it was wiped at the start of
    // the pass and the status said the course ran.
    let mut c = w.a.course().await.unwrap();
    c.paused = paused::ESCROW_BEHIND.into();
    save(w.a.db(), &c).await.unwrap();
    *w.a.who.refuses.lock().unwrap() = Some(code::CRYPTO);
    let failed = w.advance(&w.a, None).await.expect_err("an error, no pause");
    assert!(!local(&failed), "{failed}");
    assert_eq!(w.a.course().await.unwrap().paused, paused::ESCROW_BEHIND, "the word stands");
    assert_eq!(w.objects(), before);
    // And a pass that goes on takes it away.
    *w.a.who.refuses.lock().unwrap() = None;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
}

/// A storage that counts the listings of the catalogues of the root.
struct Listed {
    inner: LocalDir,
    lists: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Storage for Listed {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        if prefix == CATALOGUE_PREFIX {
            self.lists.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.inner.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        self.inner.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.inner.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        self.inner.put_if_absent(key, data).await
    }
}

/// Row 154 of §11: the flag of a re-creation met on another device is
/// looked at again by every look of the vault, and a course that waits
/// for that one by every pass. Both ask for the manifests of the
/// catalogues the flag names, one request each. Before, each listed the
/// root under `v2-`, whose answer names every object of every catalogue
/// — the whole of a vault being carried. The root is listed where a
/// catalogue that came since must be found: by a start, and by the step
/// of the switch once none it knew is left.
#[tokio::test]
async fn a_course_met_elsewhere_is_looked_at_again_without_listing_the_root() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let foreign = World::foreign_catalogue(&w.root());
    let refused = w.start(&w.b, None).await.map_err(word).unwrap_err();
    assert!(refused.contains(words::ELSEWHERE), "{refused}");
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let look = || async {
        let (root, lists) = (w.root(), lists.clone());
        w.b.on(config::CLOUD_BACKEND).await;
        let open = move || Ok(Box::new(Listed { inner: LocalDir::new(&root), lists: lists.clone() }) as Box<dyn Storage>);
        let out = vault::settle(&w.b.sources(), open).await.unwrap();
        w.b.on("folder").await;
        out
    };
    let status = look().await;
    assert!(status.course.as_ref().is_some_and(|c| c.elsewhere), "it is still there: {status:?}");
    // Cancelled there: the flag goes at the next look.
    std::fs::remove_dir_all(&foreign).unwrap();
    let status = look().await;
    assert!(status.course.is_none(), "{:?}", status.course);
    assert_eq!(lists.load(Ordering::SeqCst), 0, "the root is never listed by a look");

    // A course that waits for the one elsewhere before its switch.
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let foreign = World::foreign_catalogue(&w.root());
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = lists.clone();
    *w.before.lock().unwrap() = Some(Arc::new(move |method: &str, key: &str| {
        if method == "GET" && key == CATALOGUE_PREFIX {
            counted.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let status = w.advance(&w.a, None).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ELSEWHERE), "{status:?}");
    let found = lists.load(Ordering::SeqCst);
    assert!(found >= 1, "the step of the switch lists the root to find it");
    for _ in 0..3 {
        let status = w.advance(&w.a, None).await.expect("a pause");
        assert_eq!(status.paused.as_deref(), Some(paused::ELSEWHERE), "{status:?}");
    }
    assert_eq!(lists.load(Ordering::SeqCst), found, "a course that waits lists nothing");
    // Cancelled there: the root is listed for one that came since, none
    // is found, and the course switches.
    std::fs::remove_dir_all(&foreign).unwrap();
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED);
    assert!(lists.load(Ordering::SeqCst) > found, "listed again before the switch");
}

impl<'x> EscrowOf<'x> {
    /// Another device with the same twelve words.
    async fn with_the_words_of(device: &'x Device, fake: &crate::fake::Fake, other: &Device) -> EscrowOf<'x> {
        let rk = crate::escrow::load_rk(&other.boxed).await.unwrap().expect("the words");
        crate::escrow::save_rk(&device.boxed, &rk, 1).await.unwrap();
        let store = crate::escrow::HttpEscrowStore::new(fake.vault_hosts(), Arc::new(crate::fake::FixedSigner));
        EscrowOf { device, store, lock: veydan_lock::Lock::new(device.db().clone()) }
    }

    /// The daily write of the escrow of the device, as on the app (the
    /// backend is Veydan Cloud).
    async fn daily(&self, force: bool) -> bool {
        self.device.on(config::CLOUD_BACKEND).await;
        let out = self.refresh(force).await.expect("the escrow");
        self.device.on("folder").await;
        out
    }

    /// The daily check of the escrow, as `recovery::check_escrow` of the
    /// app runs it.
    async fn check(&self) -> bool {
        self.device.on(config::CLOUD_BACKEND).await;
        let sources = crate::escrow::Sources { lock: &self.lock, db: self.device.db(), signer: &TestSigner, pq: None, api: None, notes: None };
        let out = crate::overwritten::check(&sources, &self.store, &self.device.boxed).await.expect("the check");
        self.device.on("folder").await;
        out
    }

    /// The vault the escrow at the host names now.
    async fn names(&self) -> String {
        let rk = crate::escrow::load_rk(&self.device.boxed).await.unwrap().expect("the words");
        let bytes = self.store.get(&rk.escrow_auth().unwrap()).await.expect("an escrow at the host");
        crate::escrow::open_any(&rk, bytes).await.expect("opens").base.sync.vault_id.clone()
    }
}

/// Row 133 of §11, the second line (what the server does not refuse: an
/// escrow of version 1 under the words): a device with the same twelve
/// words that never moves to the vault made anew — an app of an older
/// build, which does not read the pointer — writes its escrow again at
/// its daily check, naming the old vault. The word «an escrow named the
/// new vault» in the origin is said once: before the first round step 9
/// went by it without reading the escrow, the old vault was deleted, and
/// the words restored from the escrow that stood at the host led to a
/// vault that was gone. A creator that keeps the words reads the escrow
/// at every pass of step 9: what was written over it is read, the escrow
/// written again, the status tells `escrow_old_build`, and the old vault
/// stays (`escrow_behind`). No time lifts that — the first round let the
/// old vault go after three quiet days, and an app opened once a week
/// writes once a week: it goes when the words are issued anew, which the
/// older build does not know.
#[tokio::test]
async fn an_escrow_written_over_by_an_older_build_keeps_the_old_vault() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    assert_eq!(w.a.bound().await, c.to_id);
    // The escrow of A names the vault made anew, and its look says so in
    // the origin of that vault: the word step 9 went by.
    assert!(a.daily(false).await);
    w.settle(&w.a).await;
    assert_eq!(a.names().await, c.to_id);
    assert!(!w.settle(&w.a).await.escrow_old_build);

    // B, with the same words, never moves: it writes its escrow again.
    let b = EscrowOf::with_the_words_of(&w.b, &fake, &w.a).await;
    assert_eq!(w.b.bound().await, w.old);
    assert!(b.daily(true).await);
    assert_eq!(a.names().await, w.old, "the escrow at the host names the old vault");
    let old = w.old_objects();
    assert!(!old.is_empty());

    w.day_of_deletion(&w.a).await;
    let status = w.advance_refreshing(&w.a, &fake, &a).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    assert_eq!(status.way_out.as_deref(), Some(way_out::RECOVERY_KEY_REISSUE));
    whole(&old, &w.old_objects(), "an escrow written over");
    assert_eq!(a.names().await, c.to_id, "written again at once");
    assert!(w.settle(&w.a).await.escrow_old_build, "the status tells of the older build");
    let flag = vault::escrow_overwritten(w.a.db(), None).await.expect("the flag");
    assert_eq!(flag.vault_id, w.old);
    let told = vault::Told { vault: c.to_id.clone(), count: 1 };
    assert_eq!(flag.told, Some(told), "the look said it in the origin of the vault");

    // Nothing is written over it, pass after pass: no time lets the old
    // vault go.
    for _ in 0..3 {
        let status = w.advance_refreshing(&w.a, &fake, &a).await.expect("a pause");
        assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    }
    whole(&old, &w.old_objects(), "passes later");
    assert!(w.settle(&w.a).await.escrow_old_build);
    // B writes again, and the daily check of A reads it: seen again, and
    // A wrote its escrow again.
    assert!(b.daily(true).await);
    assert!(a.check().await, "written again by the daily check");
    assert!(vault::escrow_overwritten(w.a.db(), None).await.is_some_and(|f| f.told.is_none()), "seen again");
    assert_eq!(a.names().await, c.to_id);
    let status = w.advance_refreshing(&w.a, &fake, &a).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "written over again");

    // Other words on this device, of a greater generation of the
    // Recovery Key, lift nothing by themselves: the generation is dealt
    // by each device and is no clock of the account (the third review,
    // m4) — these may be words another device restored. The flag of this
    // device was of the words before, the sign stays in the origin.
    let before = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.a.boxed).await.unwrap().unwrap()).unwrap();
    let anew = veydan_recovery::RecoveryKey::generate().unwrap();
    crate::escrow::save_rk(&w.a.boxed, &anew, 2).await.unwrap();
    let status = w.advance_refreshing(&w.a, &fake, &a).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    assert!(vault::escrow_overwritten(w.a.db(), None).await.is_none(), "of the words before");
    assert!(w.settle(&w.a).await.escrow_old_build, "the sign of the origin stands");
    whole(&old, &w.old_objects(), "words of a greater generation");
    // The device that issued them says so (`reissue::finish`): the older
    // build does not know the new words. The sign is lifted in the
    // origin for good, and the old vault goes.
    vault::words_issued_anew(w.a.db(), &before).await;
    let status = w.advance_refreshing(&w.a, &fake, &a).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
    assert_eq!(a.names().await, c.to_id);
    assert!(!w.settle(&w.a).await.escrow_old_build);
}

impl EscrowOf<'_> {
    /// The daily write of an app of an older build with the words of this
    /// device: an escrow of version 1 that names the vault `before`, sent
    /// with no word of what it reads.
    async fn older_build_writes(&self, fake: &crate::fake::Fake, before: &str) {
        let rk = crate::escrow::load_rk(&self.device.boxed).await.unwrap().expect("the words");
        let read = self.store.get(&rk.escrow_auth().unwrap()).await.expect("an escrow at the host");
        let mut base = crate::escrow::open_any(&rk, read).await.expect("opens").base.clone();
        base.sync.vault_id = before.to_string();
        let sealed = crate::escrow::seal(&rk, &base).await.unwrap();
        let older = crate::escrow::HttpEscrowStore::new(
            Arc::new(OlderBuild(fake.vault_hosts())),
            Arc::new(crate::fake::FixedSigner),
        );
        older.put(&crate::escrow::address_of_key(&rk).unwrap(), &sealed).await.expect("version 1 over version 1");
    }
}

/// Row 133, what the first round left (M1 of the second review): the flag
/// of an escrow written over was of the device that read it, and a
/// creator that keeps no words — a linked device — reads no escrow: it
/// went by the word of the origin, said once, and deleted the old vault
/// on its day. Now the device that reads such an escrow says so in the
/// origin of the vault made anew, beside that word, and the creator reads
/// it there: the old vault stays, and the status of the creator tells
/// `escrow_old_build` too. Words from before those the sign names lift
/// nothing; the person's word that the device is updated or gone does, on
/// any device of the vault, and for all of them.
#[tokio::test]
async fn a_creator_without_the_words_reads_of_the_older_build_in_the_origin() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    w.start(&w.a, None).await.unwrap();
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.b.bound().await, c.to_id, "B moved");
    // B keeps the words: its escrow names the vault made anew, and its
    // look says so in the origin.
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.daily(false).await);
    w.settle(&w.b).await;
    assert_eq!(b.names().await, c.to_id);
    // An older build with the same words writes; the daily check of B
    // reads it, writes its own again, and its look tells the origin.
    b.older_build_writes(&fake, &w.old).await;
    assert_eq!(b.names().await, w.old);
    assert!(b.check().await);
    assert_eq!(b.names().await, c.to_id);
    assert!(w.settle(&w.b).await.escrow_old_build);

    let old = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "the creator read the sign");
    assert!(vault::escrow_overwritten(w.a.db(), None).await.is_none(), "it read no escrow itself");
    assert!(w.settle(&w.a).await.escrow_old_build, "and its status tells");

    // Other words on this device take nothing away: only the device that
    // issues words anew lifts the sign of those before.
    vault::note_words(w.a.db(), Some("other words")).await;
    assert!(w.settle(&w.a).await.escrow_old_build);
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    vault::note_words(w.a.db(), None).await;

    // The person's word on the creator: that device is gone.
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(!w.settle(&w.a).await.escrow_old_build);
    assert!(!w.settle(&w.b).await.escrow_old_build, "lifted for the device that read it too");
    assert!(vault::escrow_overwritten(w.b.db(), None).await.is_none());
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
}

/// Row 133 (M2 of the second review): a third device that moved, C, reads
/// the escrow of the older build first, and writes its own over it —
/// which names the vault made anew. The creator, with the same words,
/// then reads the escrow of C: nothing in it names the old vault, and
/// after the first round it deleted the old vault while the older build
/// went on writing. Now C says what it read in the origin, the creator
/// reads it there, and the old vault stays until the person's word.
#[tokio::test]
async fn an_escrow_written_again_by_a_device_that_moved_does_not_hide_the_older_build() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    assert!(a.daily(false).await);
    w.settle(&w.a).await;
    // C moved, with the same words.
    w.b.sync().await;
    assert_eq!(w.b.bound().await, c.to_id);
    let third = EscrowOf::with_the_words_of(&w.b, &fake, &w.a).await;
    third.daily(true).await;
    // The older build writes; C reads it first and writes its own again.
    third.older_build_writes(&fake, &w.old).await;
    assert!(third.check().await);
    assert_eq!(a.names().await, c.to_id, "the escrow at the host names the vault made anew again");
    w.settle(&w.b).await;

    let old = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_refreshing(&w.a, &fake, &a).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "the creator read the escrow of C");
    assert!(vault::escrow_overwritten(w.a.db(), None).await.is_none(), "which names no vault before");
    assert!(w.settle(&w.a).await.escrow_old_build);

    // The person's word, on C.
    vault::old_build_gone(w.b.db()).await.unwrap();
    assert!(!w.settle(&w.b).await.escrow_old_build);
    let status = w.advance_refreshing(&w.a, &fake, &a).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
    assert!(!w.settle(&w.a).await.escrow_old_build);
}

/// R4-1 of the QA of 2026-12-10: after a move every device with the twelve
/// words writes its escrow anew, naming the vault made anew, and each one
/// after the first read the one before it from the server — every read
/// is a card «someone has your 12 words» on every device of the owner
/// (vstore tells `escrow.read`; the reading device alone knows it was its
/// own). Now a write leaves a note of what it wrote in the vault, and a
/// device with the same words knows that object by it without a read:
/// whichever moves first — the creator, or a device restored by the
/// words, also one that did not see the last write before the move (the
/// carry took its note along) — and the follow of the other, the daily
/// looks and the day of the deletion read no escrow.
#[tokio::test]
async fn a_move_reads_no_escrow_on_the_devices_with_the_words() {
    use crate::escrow::EscrowStore as _;
    let _turn = TURN.lock().await;
    let reads = |fake: &crate::fake::Fake| fake.log().iter().filter(|l| l.starts_with("GET /vault/v1/escrow/")).count();
    for (creator_first, stale) in [(true, false), (false, false), (false, true)] {
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let w = World::new().await;
        // A keeps the words and wrote its escrow.
        let a = EscrowOf::holding(&w.a, &fake).await;
        assert!(a.refresh(false).await.unwrap());
        // B was restored by them: the restore read the escrow, once.
        let b = EscrowOf::with_the_words_of(&w.b, &fake, &w.a).await;
        let rk = crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap();
        let bytes = b.store.get(&rk.escrow_auth().unwrap()).await.unwrap();
        let plain = crate::escrow::open_any(&rk, bytes.clone()).await.unwrap();
        let address = crate::escrow::address_of_key(&rk).unwrap();
        let answers = crate::escrow::ClassicalAnswers::default();
        crate::escrow::note_restored(&w.b.boxed, &address, &plain, crate::escrow::sha256_hex(&bytes), &answers)
            .await
            .unwrap();
        assert!(!b.refresh(false).await.unwrap(), "the escrow it read is the one it would write");
        if stale {
            // A writes the same again: B knows the object before it.
            crate::escrow::write_once_more(&w.a.boxed, &address).await.unwrap();
            assert!(a.refresh(false).await.unwrap());
        }
        let before = reads(&fake);
        assert_eq!(before, 1, "the read of the restore");

        w.start(&w.a, None).await.unwrap();
        let c = w.a.course().await.unwrap();
        // Each device moves and writes its escrow anew, as the listener of
        // its binding does.
        let (first, second) = match creator_first {
            true => ((&w.a, &a), (&w.b, &b)),
            false => ((&w.b, &b), (&w.a, &a)),
        };
        first.0.sync().await;
        assert_eq!(first.0.bound().await, c.to_id);
        assert!(first.1.refresh(false).await.unwrap(), "the first names the vault made anew");
        second.0.sync().await;
        assert_eq!(second.0.bound().await, c.to_id);
        assert!(!second.1.refresh(false).await.unwrap(), "the second finds it written ({creator_first}, {stale})");
        for e in [&a, &b] {
            assert!(!e.refresh(false).await.unwrap());
            assert!(!e.refresh(true).await.unwrap(), "the daily look");
        }
        let standing = b.store.head(&address).await.unwrap().map(|etag| etag.trim_matches('"').to_string());
        for d in [&w.a, &w.b] {
            let known = crate::escrow::load_state(&d.boxed).await.unwrap().unwrap().sealed_sha256;
            assert_eq!(known, standing, "both know the escrow that stands");
        }
        w.a.sync().await;
        w.b.sync().await;
        w.day_of_deletion(&w.a).await;
        assert_eq!(w.advance_refreshing(&w.a, &fake, &a).await.unwrap().stage, "done");
        assert_eq!(reads(&fake), before, "no escrow was read since the restore ({creator_first}, {stale})");
        assert_eq!(a.names().await, c.to_id);
    }
}

impl World {
    /// The vault `d` is bound to, which lives in `catalogue`, opened as a
    /// device of its own would.
    async fn vault_of(&self, d: &Device, catalogue: &str) -> Engine {
        let binding = config::load_binding(d.db()).await.unwrap();
        let storage = config::rooted(Box::new(LocalDir::new(self.root())), catalogue).unwrap();
        Engine::with_key(storage, &Vmk::from_base64(&binding.vmk_b64).unwrap(), &binding.vault_id, "reader")
    }
}

/// The third review of the branch, M1: the sign of an escrow written over
/// lived in the origin of one vault. A vault made anew from that one
/// started without it, and the device that had told it took its own flag
/// for lifted elsewhere at its first look there: the creator of the
/// second re-creation deleted its old vault, and the creator of the
/// first, bound beyond its vault, read no sign where it was bound. Now
/// the origin of the vault made anew takes the signs and the lifts of the
/// one before, and a flag that is not lifted is told again.
#[tokio::test]
async fn the_sign_of_an_older_build_goes_on_into_a_vault_made_anew_again() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!(w.b.bound().await, first.to_id);
    // B keeps the words; an older build with the same words writes, the
    // daily check of B reads it, and its look tells the origin of `N`.
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.daily(false).await);
    w.settle(&w.b).await;
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    assert!(w.settle(&w.b).await.escrow_old_build);
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();
    let told = |vault: &str| Some(vault::Told { vault: vault.to_string(), count: 1 });
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await.unwrap().told, told(&first.to_id));

    // B makes `N` anew into `N2`; both devices move on.
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (second.to_id.clone(), second.to_id.clone()));
    let origin = w.vault_of(&w.b, &second.catalogue).await.read_origin().await.unwrap().expect("the origin of N2");
    assert_eq!(origin.escrow_over_at(&address), Some(1), "the origin of N2 starts with the sign of N");
    // The flag of B is told where B is bound now, not dropped; the
    // status of both tells of the older build.
    assert!(w.settle(&w.b).await.escrow_old_build);
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await.expect("the flag stays").told, told(&second.to_id));
    assert!(w.settle(&w.a).await.escrow_old_build);

    // Neither old vault goes: not `N` of the second re-creation, whose
    // creator keeps the words, nor `O` of the first, whose creator is
    // bound beyond its vault and keeps none.
    let before = w.objects();
    w.day_of_deletion(&w.b).await;
    let status = w.advance_refreshing(&w.b, &fake, &b).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    let kept = |objects: BTreeMap<String, Vec<u8>>| -> Vec<String> {
        objects.into_keys().filter(|k| !k.starts_with(&catalogue_of(&second.catalogue))).collect()
    };
    assert_eq!(kept(w.objects()), kept(before), "nothing of O or of N went");

    // The person's word, on the creator of the first: lifted in the
    // origin where both are bound, and both old vaults go.
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(!w.settle(&w.a).await.escrow_old_build);
    assert!(!w.settle(&w.b).await.escrow_old_build);
    assert!(vault::escrow_overwritten(w.b.db(), None).await.is_none(), "lifted for the device that read it");
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty(), "O is deleted");
    let status = w.advance_refreshing(&w.b, &fake, &b).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
}

/// The fourth review of the branch, m1: a pass that begins at the stage
/// of the deletion (the app was closed after the check) carried no sign
/// over from the old vault, and the question of the escrow never read its
/// origin: a device that had not moved told the sign there, and the old
/// vault went. Now the origin of the old vault is read too, while its key
/// is in the box.
#[tokio::test]
async fn a_pass_that_begins_at_the_deletion_reads_the_sign_told_in_the_old_vault() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    // `O` → `N` by A; both move. A keeps the words, and its escrow names `N`.
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    assert!(a.daily(false).await);
    w.settle(&w.a).await;
    // B, which keeps no words, makes `N` anew into `N2` and moves. A has
    // not seen the pointer yet: it is bound to `N`, the vault the course
    // of B is to delete.
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (first.to_id.clone(), second.to_id.clone()));
    // An escrow named `N2` (a device with the words that moved, and
    // wrote), as the origin of `N2` says.
    let n2 = w.vault_of(&w.b, &second.catalogue).await;
    let mut origin = n2.read_origin().await.unwrap().expect("the origin of N2");
    origin.escrow = Some(1);
    n2.write_origin(&origin).await.unwrap();
    // The course of B stands at the deletion.
    w.day_of_deletion(&w.b).await;
    sqlx::query("UPDATE cloud_vault_move SET stage = ?").bind(stage::DELETING).execute(w.b.db()).await.unwrap();
    // An older build with the words writes, naming `O`; A reads it at its
    // daily check and tells the origin of the vault it is bound to.
    a.older_build_writes(&fake, &w.old).await;
    assert!(a.check().await);
    assert!(vault::escrow_overwritten(w.a.db(), None).await.is_some());
    w.settle(&w.a).await;
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.a.boxed).await.unwrap().unwrap()).unwrap();
    let told = w.vault_of(&w.a, &first.catalogue).await.read_origin().await.unwrap().expect("the origin of N");
    assert_eq!(told.escrow_over_at(&address), Some(1), "told in the vault before");
    assert!(!n2.read_origin().await.unwrap().expect("the origin of N2").escrow_over_stands());

    let before = w.objects();
    let status = w.advance_escrow(&w.b, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    assert_eq!(w.b.course().await.unwrap().stage, stage::SWITCHED, "back to the tail");
    assert_eq!(w.objects(), before, "nothing of the vault before went");
}

/// The fourth review of the branch, m3: the lifts of an origin count the
/// sightings told in it. A creator bound beyond the vault it made judged
/// the signs of both origins by the lifts of both: a lift of the vault it
/// made, counted there, took away a sighting told later where the devices
/// are bound, and the old vault went. Now the lifts of the vault of the
/// binding alone decide.
#[tokio::test]
async fn the_lifts_of_the_vault_of_the_binding_decide_which_sign_stands() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let n = w.vault_of(&w.a, &first.catalogue).await;
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (second.to_id.clone(), second.to_id.clone()));
    let n2 = w.vault_of(&w.b, &second.catalogue).await;
    let words = "ab".repeat(32);
    // Where the devices are bound: a word lifted the first sighting, and
    // an escrow of the older build read since counts 2.
    let mut bound = n2.read_origin().await.unwrap().expect("the origin of N2");
    bound.escrow = Some(1);
    bound.lift_escrow_over(&words, 1);
    assert_eq!(bound.escrow_over_seen(&words), Some(2));
    n2.write_origin(&bound).await.unwrap();
    // The vault before it counted on its own: lifted to 2 by a device
    // that stayed there a while.
    let mut made = n.read_origin().await.unwrap().expect("the origin of N");
    made.escrow = Some(1);
    made.lift_escrow_over(&words, 2);
    n.write_origin(&made).await.unwrap();

    // The creator of the first re-creation, bound beyond its vault.
    let old = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    // (The pass wrote the lifts of `N2` back into the origin of `O`: n1.)
    let keys = |objects: BTreeMap<String, Vec<u8>>| objects.into_keys().collect::<Vec<_>>();
    assert_eq!(keys(w.old_objects()), keys(old), "the sighting told where the devices are bound stands");

    // The person's word there, of the count this device read: `O` goes.
    assert!(w.settle(&w.a).await.escrow_old_build);
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(!w.settle(&w.a).await.escrow_old_build);
    let lifted = n2.read_origin().await.unwrap().expect("the origin of N2");
    assert_eq!((lifted.escrow_over_lifted_to(&words), lifted.escrow_over_stands()), (2, false));
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
}

/// The fourth review of the branch, m3, at the carry of every pass after
/// the switch: the origin of the old vault gives its signs that stand,
/// and none of its lifts — they count what was told there since, and a
/// sighting told in the vault made anew is not theirs to take away.
#[tokio::test]
async fn a_lift_of_the_old_vault_takes_no_sign_told_in_the_new_one() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let o = w.vault_of(&w.a, "").await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let n = w.vault_of(&w.a, &c.catalogue).await;
    let words = "ab".repeat(32);
    // In `N`: a word lifted the first sighting, one read since counts 2.
    let mut made = n.read_origin().await.unwrap().expect("the origin of N");
    made.escrow = Some(1);
    made.lift_escrow_over(&words, 1);
    assert_eq!(made.escrow_over_seen(&words), Some(2));
    n.write_origin(&made).await.unwrap();
    // In `O`, by a device that had not moved: those words told and lifted
    // twice, and a sign of other words that stands (the carry has a reason
    // to write).
    let other = "cd".repeat(32);
    let mut before = o.read_origin().await.unwrap().expect("the origin of O");
    before.lift_escrow_over(&words, 2);
    assert_eq!(before.escrow_over_seen(&other), Some(1));
    o.write_origin(&before).await.unwrap();

    let old = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "the sign told in N stands");
    let made = n.read_origin().await.unwrap().expect("the origin of N");
    assert_eq!((made.escrow_over_at(&words), made.escrow_over_lifted_to(&words)), (Some(2), 1));
    assert_eq!(made.escrow_over_at(&other), Some(1), "what stands in O came over");
}

/// The fifth review of the branch, n1, over two days: the lifts were
/// written where the devices are bound and nowhere else, so the origin of
/// the vault before counted on from where it stood. A device still there
/// told its sign before the switch; the person's word came after it, in
/// the vault made anew; the next day the older build wrote again, and the
/// sighting joined the sign of the old origin, at the very count the word
/// had lifted: it stood for nothing, and the old vault went. Now every
/// pass of step 9 writes the lifts back into the origins behind, and the
/// sighting of the second day counts one above the word.
#[tokio::test]
async fn a_sighting_told_in_the_old_vault_after_the_word_stands() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    // `O0` → `O` by A; both move. A keeps the words, an older build with
    // the same words writes, and the look of A tells the origin of `O`.
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    assert!(a.daily(false).await);
    w.settle(&w.a).await;
    a.older_build_writes(&fake, &w.old).await;
    assert!(a.check().await);
    w.settle(&w.a).await;
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.a.boxed).await.unwrap().unwrap()).unwrap();
    let o = w.vault_of(&w.a, &first.catalogue).await;
    assert_eq!(o.read_origin().await.unwrap().expect("the origin of O").escrow_over_at(&address), Some(1));
    // `O` → `N` by B, which keeps no words and moves; A stays in `O`.
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (first.to_id.clone(), second.to_id.clone()));
    let n = w.vault_of(&w.b, &second.catalogue).await;
    // The person's word on B, after the switch: lifted in `N`.
    assert!(w.settle(&w.b).await.escrow_old_build, "the origin of N began with the sign of O");
    vault::old_build_gone(w.b.db()).await.unwrap();
    assert!(!w.settle(&w.b).await.escrow_old_build);
    assert_eq!(n.read_origin().await.unwrap().expect("the origin of N").escrow_over_lifted_to(&address), 1);

    // The day of the deletion. No escrow names `N` yet, and the old vault
    // waits for that; the pass wrote the lift back into the origin of `O`.
    let before = w.objects();
    w.day_of_deletion(&w.b).await;
    let status = w.advance_escrow(&w.b, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    let behind = o.read_origin().await.unwrap().expect("the origin of O");
    assert_eq!((behind.escrow_over_lifted_to(&address), behind.escrow_over_stands()), (1, false));

    // The next day: a device with the words that moved wrote an escrow
    // that names `N`, as the origin of `N` says — and the older build
    // writes again; A, still in `O`, reads it and tells the origin there.
    let mut made = n.read_origin().await.unwrap().expect("the origin of N");
    made.escrow = Some(1);
    n.write_origin(&made).await.unwrap();
    a.older_build_writes(&fake, &w.old).await;
    assert!(a.check().await);
    w.settle(&w.a).await;
    let told = Some(vault::Told { vault: first.to_id.clone(), count: 2 });
    assert_eq!(vault::escrow_overwritten(w.a.db(), None).await.expect("the flag of A").told, told);
    w.day_of_deletion(&w.b).await;
    let status = w.advance_escrow(&w.b, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    let kept = |objects: BTreeMap<String, Vec<u8>>| -> Vec<String> {
        objects.into_keys().filter(|k| k.starts_with(&catalogue_of(&first.catalogue))).collect()
    };
    assert_eq!(kept(w.objects()), kept(before), "nothing of O went");
    // The pass carried the sign into `N`: the status of B tells it, and
    // the person's word, of this count now, lets the old vault go.
    assert!(w.settle(&w.b).await.escrow_old_build);
    vault::old_build_gone(w.b.db()).await.unwrap();
    assert!(!w.settle(&w.b).await.escrow_old_build);
    let status = w.advance_escrow(&w.b, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(kept(w.objects()).is_empty(), "O is deleted");
}

/// n1, where the creator is bound beyond the vault it made: a device
/// still in that vault (`N`) tells its origin, and the lifts are of the
/// vault the devices are bound to (`N2`). The pass writes them back into
/// the origin of `N` and of `O`, so a sighting told there after the word
/// counts above it — one of words no origin behind had a sign of, too.
#[tokio::test]
async fn the_lifts_of_the_binding_reach_every_origin_behind_it() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    // The account has an escrow of the twelve words, on a device that
    // is not here.
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    let o = w.vault_of(&w.a, "").await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let n = w.vault_of(&w.a, &first.catalogue).await;
    let words = "ab".repeat(32);
    // Told in `N` before it was made anew: `N2` begins with the sign.
    let mut made = n.read_origin().await.unwrap().expect("the origin of N");
    assert_eq!(made.escrow_over_seen(&words), Some(1));
    n.write_origin(&made).await.unwrap();
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (second.to_id.clone(), second.to_id.clone()));
    let n2 = w.vault_of(&w.b, &second.catalogue).await;
    // The word, where the devices are bound; and an escrow names `N2`.
    assert!(w.settle(&w.a).await.escrow_old_build);
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(!w.settle(&w.a).await.escrow_old_build);
    let bound = n2.read_origin().await.unwrap().expect("the origin of N2");
    assert_eq!((bound.escrow_over_lifted_to(&words), bound.escrow), (1, None));

    // The day of the deletion of `O`, by A: no escrow names `N2` yet.
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    let old = w.old_objects();
    for (vault, name) in [(&n, "N"), (&o, "O")] {
        let behind = vault.read_origin().await.unwrap().unwrap_or_else(|| panic!("the origin of {name}"));
        assert_eq!((behind.escrow_over_lifted_to(&words), behind.escrow_over_stands()), (1, false), "{name}");
    }
    // The next day a device still in `N` reads the older build again and
    // tells the origin of `N`, as its look does; an escrow names `N2`.
    let mut behind = n.read_origin().await.unwrap().expect("the origin of N");
    assert_eq!(behind.escrow_over_seen(&words), Some(2), "one above the word");
    n.write_origin(&behind).await.unwrap();
    let mut bound = n2.read_origin().await.unwrap().expect("the origin of N2");
    bound.escrow = Some(1);
    n2.write_origin(&bound).await.unwrap();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "the sighting told in N after the word stands");
}

/// The sixth review of the branch, 3: the lifts went back into the
/// origins behind only in a pass of step 9, days after the person's word.
/// A sighting told into the origin of the old vault between the word and
/// that pass joined a count the word had lifted already, and the old
/// vault went. Now every pass after the switch writes them back: the pass
/// that follows the word here is days before the deletion, and the
/// sighting told after it counts one above the word.
#[tokio::test]
async fn a_sighting_told_in_the_old_vault_before_the_day_of_the_deletion_stands() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    // `O0` → `O` by A; both move. A keeps the words, an older build with
    // the same words writes, and the look of A tells the origin of `O`.
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    assert!(a.daily(false).await);
    w.settle(&w.a).await;
    a.older_build_writes(&fake, &w.old).await;
    assert!(a.check().await);
    w.settle(&w.a).await;
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.a.boxed).await.unwrap().unwrap()).unwrap();
    let o = w.vault_of(&w.a, &first.catalogue).await;
    assert_eq!(o.read_origin().await.unwrap().expect("the origin of O").escrow_over_at(&address), Some(1));
    // `O` → `N` by B, which keeps no words and moves; A stays in `O`.
    assert_eq!(w.start(&w.b, None).await.unwrap().stage, stage::SWITCHED);
    let second = w.b.course().await.unwrap();
    w.b.sync().await;
    assert_eq!((w.a.bound().await, w.b.bound().await), (first.to_id.clone(), second.to_id.clone()));
    let n = w.vault_of(&w.b, &second.catalogue).await;
    // The person's word on B, after the switch: lifted in `N`, and the
    // pass that follows the word (`drive_later` of the command) takes
    // the lift into the origin of `O`, days before anything is deleted.
    assert!(w.settle(&w.b).await.escrow_old_build, "the origin of N began with the sign of O");
    vault::old_build_gone(w.b.db()).await.unwrap();
    assert!(!w.settle(&w.b).await.escrow_old_build);
    assert_eq!(n.read_origin().await.unwrap().expect("the origin of N").escrow_over_lifted_to(&address), 1);
    assert_eq!(o.read_origin().await.unwrap().expect("the origin of O").escrow_over_lifted_to(&address), 0);
    let status = w.advance_escrow(&w.b, &fake).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::SWITCHED, None), "{status:?}");
    let behind = o.read_origin().await.unwrap().expect("the origin of O");
    assert_eq!((behind.escrow_over_lifted_to(&address), behind.escrow_over_stands()), (1, false));

    // The older build writes again; A, still in `O`, reads it and tells
    // the origin there: one above the word.
    a.older_build_writes(&fake, &w.old).await;
    assert!(a.check().await);
    w.settle(&w.a).await;
    let told = Some(vault::Told { vault: first.to_id.clone(), count: 2 });
    assert_eq!(vault::escrow_overwritten(w.a.db(), None).await.expect("the flag of A").told, told);

    // The day of the deletion, the first pass of step 9: an escrow names
    // `N`, and the sighting stands all the same.
    let mut made = n.read_origin().await.unwrap().expect("the origin of N");
    made.escrow = Some(1);
    n.write_origin(&made).await.unwrap();
    let before = w.objects();
    w.day_of_deletion(&w.b).await;
    let status = w.advance_escrow(&w.b, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    let kept = |objects: BTreeMap<String, Vec<u8>>| -> Vec<String> {
        objects.into_keys().filter(|k| k.starts_with(&catalogue_of(&first.catalogue))).collect()
    };
    assert_eq!(kept(w.objects()), kept(before), "nothing of O went");
}

/// The sixth review of the branch, 2: the lifts written back into the
/// origin of the old vault were a condition of step 9. They grow its
/// `origin.bin`, and an account at its quota — it keeps the vault twice —
/// is refused that: every pass paused `quota`, and the old vault, whose
/// going frees the room, was never deleted. Now the write is best effort.
#[tokio::test]
async fn the_old_vault_goes_at_the_quota_without_the_lifts_written_back() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    // The account has an escrow of the twelve words, on a device that
    // is not here.
    fake.usage_escrow(Some(1));
    let w = World::new().await;
    let o = w.vault_of(&w.a, "").await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let first = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let n = w.vault_of(&w.a, &first.catalogue).await;
    // A sign told in `N`, the person's word over it, and an escrow that
    // names `N`: the origin of `O` has nothing of the lift.
    let words = "ab".repeat(32);
    let mut made = n.read_origin().await.unwrap().expect("the origin of N");
    assert_eq!(made.escrow_over_seen(&words), Some(1));
    made.escrow = Some(1);
    n.write_origin(&made).await.unwrap();
    assert!(w.settle(&w.a).await.escrow_old_build);
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(!w.settle(&w.a).await.escrow_old_build);
    assert_eq!(n.read_origin().await.unwrap().expect("the origin of N").escrow_over_lifted_to(&words), 1);
    let behind = o.read_origin().await.unwrap().expect("the origin of O");
    assert_eq!(behind.escrow_over_lifted_to(&words), 0);

    // The day of the deletion at the wall: no write goes through.
    w.day_of_deletion(&w.a).await;
    *w.wall.lock().unwrap() = Some("quota");
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), ("done", None), "{status:?}");
    assert!(w.old_objects().is_empty(), "O is deleted");
    *w.wall.lock().unwrap() = None;
}

/// The look of the vault of `d`, as [`World::settle`]; `up`: whether the
/// storage answers.
async fn look(w: &World, d: &Device, up: bool) -> Result<VaultStatus, CloudError> {
    let root = w.root();
    d.on(config::CLOUD_BACKEND).await;
    let out = vault::settle(&d.sources(), || match up {
        true => Ok(Box::new(LocalDir::new(&root)) as Box<dyn Storage>),
        false => Err(AppError::other("no network")),
    })
    .await;
    d.on("folder").await;
    out
}

/// The fifth review of the branch, n4, over three days: the person's
/// word was kept owed when the look after it failed, and written by a
/// look days later — over a sighting told meanwhile, at the count the
/// word named. Now a word the look right after it did not write is not
/// taken: the flag and what was owed are as before, the answer is the
/// failure, and the sign stands until the word is said again.
#[tokio::test]
async fn a_word_the_look_could_not_write_is_not_taken() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let course = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    // B keeps the words; an older build writes, B reads it and tells the
    // origin; the status of A tells of it.
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.daily(false).await);
    w.settle(&w.b).await;
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    assert!(w.settle(&w.b).await.escrow_old_build);
    assert!(w.settle(&w.a).await.escrow_old_build);
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();
    let n = w.vault_of(&w.a, &course.catalogue).await;
    let sign = || async { n.read_origin().await.unwrap().expect("the origin of N").escrow_over_at(&address) };
    assert_eq!(sign().await, Some(1));

    // The first day: the word on A, and on B, with no network.
    let told = vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of B");
    for d in [&w.a, &w.b] {
        let refused = vault::say_old_build_gone(d.db(), || look(&w, d, false)).await.expect_err("not taken");
        assert_eq!(refused.code, crate::escrow::words::VAULT_UNREACHABLE);
        assert!(vault::owed_lifts(d.db()).await.is_empty(), "nothing is kept for a later look");
    }
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await, Some(told), "the flag of B is as it was");
    // The second day: the older build writes again, B reads and tells.
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    assert!(w.settle(&w.b).await.escrow_old_build);
    // The third day: the network is back. The sign stands for both, and
    // the old vault stays on its day.
    assert!(w.settle(&w.a).await.escrow_old_build, "the word of the first day lifted nothing");
    assert_eq!(sign().await, Some(1));
    let old = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "kept for the older build");
    // The word said again, with the vault at hand: written at once.
    let status = vault::say_old_build_gone(w.a.db(), || look(&w, &w.a, true)).await.expect("taken");
    assert!(!status.escrow_old_build);
    assert_eq!(sign().await, None);
    assert!(vault::owed_lifts(w.a.db()).await.is_empty());
    assert!(!w.settle(&w.b).await.escrow_old_build);
}

/// The sixth review of the branch, 4: a word the look could not write
/// was taken back by putting the flag and what was owed as they were
/// before it — over whatever came meanwhile. The look after the word
/// lasts as long as the network lets it, and the daily check of the
/// escrow waits for no lane of it: the older build wrote again, the check
/// raised the flag of that sighting, and the word taken back put the flag
/// of the sighting before in its place, told already — the new one was
/// never told. So with the words issued anew meanwhile: the lift they owe
/// went with the snapshot. Now only the word itself is taken back.
#[tokio::test]
async fn a_word_taken_back_leaves_what_the_check_found_meanwhile() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let course = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    // B keeps the words; an older build writes, B reads it and tells the
    // origin.
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.daily(false).await);
    w.settle(&w.b).await;
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    assert!(w.settle(&w.b).await.escrow_old_build);
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();
    let n = w.vault_of(&w.a, &course.catalogue).await;
    let sign = || async { n.read_origin().await.unwrap().expect("the origin of N").escrow_over_at(&address) };
    assert_eq!(sign().await, Some(1));
    let told = Some(vault::Told { vault: course.to_id.clone(), count: 1 });
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of B").told, told);

    // The word on B with no network. While the look after it waits, the
    // older build writes again and the daily check of B reads it; and
    // words of before are issued anew here.
    let other = "cd".repeat(32);
    let looks = std::sync::atomic::AtomicU32::new(0);
    let refused = vault::say_old_build_gone(w.b.db(), || async {
        if looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            assert!(vault::escrow_overwritten(w.b.db(), None).await.is_none(), "the word took the flag");
            assert_eq!(vault::owed_lifts(w.b.db()).await.get(&address), Some(&1), "and owes its lift");
            b.older_build_writes(&fake, &w.old).await;
            assert!(b.check().await);
            vault::words_issued_anew(w.b.db(), &other).await;
        }
        look(&w, &w.b, false).await
    })
    .await
    .expect_err("not taken");
    assert_eq!(refused.code, crate::escrow::words::VAULT_UNREACHABLE);
    // The word is taken back, and nothing else: the flag is the one of
    // the sighting the check made, not told yet, and the lift of the
    // words issued anew is owed still.
    let flag = vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of the check");
    assert_eq!((flag.address.as_str(), flag.told), (address.as_str(), None));
    let owed = BTreeMap::from([(other.clone(), origin::ESCROW_OVER_FOR_GOOD)]);
    assert_eq!(vault::owed_lifts(w.b.db()).await, owed);
    // The network is back, and the word is said on A, which knows the
    // sign as the origin has it: the sighting B told. The one its check
    // made since is told by the look of B, one above that word.
    let status = vault::say_old_build_gone(w.a.db(), || look(&w, &w.a, true)).await.expect("taken");
    assert!(!status.escrow_old_build);
    assert_eq!(sign().await, None);
    assert!(w.settle(&w.b).await.escrow_old_build, "the sighting of the check stands");
    assert_eq!(sign().await, Some(2));
    let told = Some(vault::Told { vault: course.to_id.clone(), count: 2 });
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of B").told, told);
    assert_eq!(vault::owed_lifts(w.b.db()).await, owed, "owed until an origin carries a sign of those words");
}

/// The seventh round of the branch, 3: a word that leaves no lift of its
/// own owed — the address of its flag is lifted for good already (words
/// were issued anew there), or the sighting of the flag was never told —
/// was taken for written whatever became of the look: what is owed looks
/// the same after a look that came to the origin and after one that
/// failed. The flag went, the answer was the failure, and the status
/// stopped telling of the older build with nothing written. Now a look
/// that failed takes such a word back too.
#[tokio::test]
async fn a_word_with_no_lift_of_its_own_is_taken_back_with_its_flag() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let course = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.daily(false).await);
    w.settle(&w.b).await;
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();

    // A sighting of B that is not told yet: the word with no network.
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    let untold = vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of B");
    assert_eq!(untold.told, None);
    assert!(vault::owed_lifts(w.b.db()).await.is_empty());
    let refused = vault::say_old_build_gone(w.b.db(), || look(&w, &w.b, false)).await.expect_err("not taken");
    assert_eq!(refused.code, crate::escrow::words::VAULT_UNREACHABLE);
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await, Some(untold), "the flag is as it was");

    // Told; then the words at that address are issued anew, which takes
    // the flag of them, and the older build writes there once more: the
    // flag of that sighting stands at an address lifted for good, until
    // a look. The word is said with no network again.
    assert!(w.settle(&w.b).await.escrow_old_build);
    let told = vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of B").told;
    assert_eq!(told, Some(vault::Told { vault: course.to_id.clone(), count: 1 }));
    vault::words_issued_anew(w.b.db(), &address).await;
    assert!(vault::escrow_overwritten(w.b.db(), None).await.is_none());
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    let again = vault::escrow_overwritten(w.b.db(), None).await.expect("the flag of the sighting since");
    assert_eq!((again.address.as_str(), &again.told), (address.as_str(), &None));
    let owed = BTreeMap::from([(address.clone(), origin::ESCROW_OVER_FOR_GOOD)]);
    assert_eq!(vault::owed_lifts(w.b.db()).await, owed);
    let refused = vault::say_old_build_gone(w.b.db(), || look(&w, &w.b, false)).await.expect_err("not taken");
    assert_eq!(refused.code, crate::escrow::words::VAULT_UNREACHABLE);
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await, Some(again), "the flag is as it was");
    assert_eq!(vault::owed_lifts(w.b.db()).await, owed, "and what was owed");

    // With the vault at hand the word is taken, and the sign goes for good.
    let status = vault::say_old_build_gone(w.b.db(), || look(&w, &w.b, true)).await.expect("taken");
    assert!(!status.escrow_old_build);
    assert!(vault::escrow_overwritten(w.b.db(), None).await.is_none());
    let n = w.vault_of(&w.a, &course.catalogue).await;
    assert_eq!(n.read_origin().await.unwrap().expect("the origin of N").escrow_over_at(&address), None);
}

/// The third review of the branch, M2: the origin is read, changed and
/// put back with no condition, so the look of one device may put its copy
/// over the sign another just wrote; an origin sealed again from what a
/// device accepted starts without it; and the flag was marked told
/// whatever the origin held. A sign that is missing was taken for lifted:
/// the status went quiet and the old vault went. Now only a lift takes a
/// sign away: the device that read the escrow tells it again, every
/// device that read the sign puts it back, and a flag is told only when
/// the origin carries its sign.
#[tokio::test]
async fn a_sign_lost_from_the_origin_is_told_again() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    w.start(&w.a, None).await.unwrap();
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    let b = EscrowOf::holding(&w.b, &fake).await;
    assert!(b.daily(false).await);
    w.settle(&w.b).await;
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    assert!(w.settle(&w.b).await.escrow_old_build);
    assert!(w.settle(&w.a).await.escrow_old_build, "A read the sign in the origin");
    let address = crate::escrow::address_of_key(&crate::escrow::load_rk(&w.b.boxed).await.unwrap().unwrap()).unwrap();
    let engine = w.vault_of(&w.b, &c.catalogue).await;
    let sign = || async { engine.read_origin().await.unwrap().and_then(|o| o.escrow_over_at(&address)) };
    assert_eq!(sign().await, Some(1));
    // The look of another device, begun before the sign was there, puts
    // its copy of the origin back: the sign is gone, and no lift with it.
    let lose = || async {
        let mut origin = engine.read_origin().await.unwrap().expect("an origin");
        origin.escrow_over.clear();
        engine.write_origin(&origin).await.unwrap();
        assert_eq!(sign().await, None);
    };
    // The device that read the escrow tells it again.
    lose().await;
    assert!(w.settle(&w.b).await.escrow_old_build);
    assert_eq!(sign().await, Some(1), "told again by the device of the flag");
    assert!(vault::escrow_overwritten(w.b.db(), None).await.is_some(), "the flag is not taken for lifted");
    // A device that only read the sign goes by what it read — the
    // creator at its step 9 — and its next look puts the sign back.
    lose().await;
    let old = w.old_objects();
    w.day_of_deletion(&w.a).await;
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "the sign was lost from the origin");
    assert!(w.settle(&w.a).await.escrow_old_build);
    assert_eq!(sign().await, Some(1), "put back by a device that read it");
    // The origin itself is gone: the look seals it again from what the
    // device accepted, and the sign is in it at the same look — an
    // origin made again started without it. Seen again meanwhile: the
    // flag joins the sign that stands, and is told where the sign is.
    std::fs::remove_file(w.root().join(catalogue_of(&c.catalogue)).join(origin::ORIGIN_KEY)).unwrap();
    assert_eq!(sign().await, None, "no origin");
    vault::note_escrow_read(w.b.db(), &address, Some(vault::EscrowRead { vault_id: &w.old, version: 1 })).await;
    assert!(vault::escrow_overwritten(w.b.db(), None).await.unwrap().told.is_none(), "seen again");
    assert!(w.settle(&w.b).await.escrow_old_build);
    assert_eq!(sign().await, Some(1), "the origin sealed again carries the sign");
    let told = vault::Told { vault: c.to_id.clone(), count: 1 };
    assert_eq!(vault::escrow_overwritten(w.b.db(), None).await.unwrap().told, Some(told));
    let status = w.advance_escrow(&w.a, &fake).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_BEHIND), "{status:?}");
    whole(&old, &w.old_objects(), "the origin was sealed again");

    // The person's word lifts it, and a lift is what a device believes:
    // nothing puts the sign back after it.
    vault::old_build_gone(w.b.db()).await.unwrap();
    assert!(!w.settle(&w.b).await.escrow_old_build);
    assert!(!w.settle(&w.a).await.escrow_old_build);
    assert_eq!(sign().await, None);
    // Written by the older build once more: one more than the lift.
    b.older_build_writes(&fake, &w.old).await;
    assert!(b.check().await);
    assert!(w.settle(&w.b).await.escrow_old_build);
    assert_eq!(sign().await, Some(2), "a sighting after the lift stands again");
    // The word lifts what the device it is said on was told of: A has
    // not looked since, and its word of before does not reach this sign.
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(w.settle(&w.a).await.escrow_old_build, "the status tells A now");
    vault::old_build_gone(w.a.db()).await.unwrap();
    assert!(!w.settle(&w.a).await.escrow_old_build);
    let status = w.advance_escrow(&w.a, &fake).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
}

/// A refresh of the escrow that fails with a word.
struct Refused(&'static str);

impl Refresh for Refused {
    fn refresh(&self, _: bool) -> BoxFuture<'_, Result<bool, CloudError>> {
        Box::pin(async move { Err(CloudError::new(self.0, "the escrow was not read")) })
    }
}

/// m5 of the second review: a creator that keeps the words deletes the
/// old vault only in a pass whose read of the escrow went through. The
/// origin said once that an escrow named the vault made anew; before, a
/// refresh that failed for anything but the network was only logged, the
/// word of the origin was taken, and the old vault went — while the
/// escrow at the server may have been written over since. Now no answer
/// (the network, a server busy or broken — its `502 storage`, `503
/// no_table` and `503 busy` too, which the second round took for
/// refusals: the third review, m1) pauses `offline`, a closed lock
/// `locked`; nothing of the old vault goes. A refusal is the pause
/// `escrow_refused` with the reason in the status and no reissue offered
/// — words issued anew mend no quota (m2; the second round said
/// `escrow_behind` and offered one). And the escrow is read again right
/// before the deletion: a pass that begins at the stage `deleting` (the
/// app was closed after the check) asks first; a refusal goes back to the
/// tail, no answer stays where it is and asks again.
#[tokio::test]
async fn the_old_vault_goes_only_in_a_pass_that_read_the_escrow() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    assert!(a.daily(false).await);
    w.settle(&w.a).await;
    assert_eq!(a.names().await, c.to_id);
    let old = w.old_objects();
    assert!(!old.is_empty());
    w.day_of_deletion(&w.a).await;
    for (word, pause) in [
        (code::TRANSPORT, paused::OFFLINE),
        ("internal", paused::OFFLINE),
        ("rate_limited", paused::OFFLINE),
        ("storage", paused::OFFLINE),
        ("no_table", paused::OFFLINE),
        ("busy", paused::OFFLINE),
        (code::LOCKED, paused::LOCKED),
        ("forbidden", paused::ESCROW_REFUSED),
        ("quota_exceeded", paused::ESCROW_REFUSED),
        (crate::escrow::words::VAULT_MOVED, paused::ESCROW_REFUSED),
        (veydan_shell::seams::pq_code::NEEDS_CONFIRM, paused::ESCROW_REFUSED),
    ] {
        // The escrow this device wrote names the vault made anew, as its
        // last look saw; a refresh that did not look says nothing of what
        // stands now, and a refusal is no leave.
        let status = w.advance_refreshing(&w.a, &fake, &Refused(word)).await.expect("a pause");
        assert_eq!(status.paused.as_deref(), Some(pause), "{word}: {status:?}");
        assert_eq!(status.stage, stage::SWITCHED, "{word}");
        if pause == paused::ESCROW_REFUSED {
            assert!(status.why.as_deref().is_some_and(|why| why.contains(word)), "{status:?}");
            assert_eq!(status.way_out, None, "no reissue mends it: {status:?}");
        }
        whole(&old, &w.old_objects(), word);
    }
    // A pass that begins at the deletion asks again before anything goes.
    let mut at_deletion = w.a.course().await.unwrap();
    at_deletion.stage = stage::DELETING.into();
    save(w.a.db(), &at_deletion).await.unwrap();
    // No answer: the stage stays, and the next pass asks again.
    let status = w.advance_refreshing(&w.a, &fake, &Refused("storage")).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::OFFLINE), "{status:?}");
    assert_eq!(status.stage, stage::DELETING, "no answer is no way back to the tail");
    whole(&old, &w.old_objects(), "no answer at the deletion");
    let status = w.advance_refreshing(&w.a, &fake, &Refused("forbidden")).await.expect("a pause");
    assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_REFUSED), "{status:?}");
    assert_eq!(status.stage, stage::SWITCHED, "back to the tail");
    whole(&old, &w.old_objects(), "at the deletion");
    // The keys of the course gone from the box at the deletion (a reset
    // of the lock): the deletion needs none, and the question is asked
    // of the vault this device is bound to. The escrow reads: the old
    // vault goes.
    save(w.a.db(), &at_deletion).await.unwrap();
    for key in [KEY_FROM, KEY_TO] {
        w.a.boxed.delete(key).await.unwrap();
    }
    let status = w.advance_refreshing(&w.a, &fake, &a).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.old_objects().is_empty());
}

/// The third review of the branch, m2: a creator that keeps the words
/// writes its escrow again on the day of the deletion, and a write the
/// server refuses — the storage is over its quota while the vault is kept
/// twice — kept the old vault for ever: the quota never came back. When
/// the look of that very pass saw the escrow that stands and it names the
/// vault made anew, there was nothing to write, and the old vault goes.
/// One that names the vault before, or none, is no leave.
#[tokio::test]
async fn a_refused_write_of_an_escrow_that_names_the_vault_made_anew_lets_the_old_one_go() {
    let _turn = TURN.lock().await;
    for stands in ["the vault made anew", "the vault before", "nothing"] {
        let fake = crate::fake::Fake::start(2).await;
        fake.add_account();
        let w = World::new().await;
        let a = EscrowOf::holding(&w.a, &fake).await;
        w.start(&w.a, None).await.unwrap();
        let c = w.a.course().await.unwrap();
        w.a.sync().await;
        assert!(a.daily(false).await);
        w.settle(&w.a).await;
        assert_eq!(a.names().await, c.to_id);
        let old = w.old_objects();
        w.day_of_deletion(&w.a).await;
        match stands {
            "the vault before" => a.older_build_writes(&fake, &w.old).await,
            "nothing" => fake.drop_escrows(),
            // Something else of the escrow changed (the generation its
            // key is in force under): a write is due, and is refused.
            _ => {
                let rk = crate::escrow::load_rk(&w.a.boxed).await.unwrap().expect("the words");
                crate::escrow::save_rk(&w.a.boxed, &rk, 2).await.unwrap();
            }
        }
        fake.refuse_escrow(Some("quota_exceeded"));
        let status = w.advance_refreshing(&w.a, &fake, &a).await;
        assert!(fake.escrow_refusals() > 0, "{stands}: a write was tried, and refused");
        if stands == "the vault made anew" {
            let status = status.unwrap();
            assert_eq!(status.stage, "done", "{stands}: {status:?}");
            assert!(w.old_objects().is_empty(), "{stands}");
            assert_eq!(a.names().await, c.to_id);
            continue;
        }
        let status = status.expect("a pause");
        assert_eq!(status.paused.as_deref(), Some(paused::ESCROW_REFUSED), "{stands}: {status:?}");
        assert!(status.why.as_deref().is_some_and(|why| why.contains("quota_exceeded")), "{status:?}");
        assert_eq!(status.way_out, None, "{status:?}");
        whole(&old, &w.old_objects(), stands);
    }
}

/// m6 of the second review: what the signer refused inside the question
/// «was the vault the root names made from ours» (`vault::made_from`) and
/// inside the look of step 9 keeps its word. Before, each of them was
/// the pause `offline`: a closed lock waited for a network that was
/// there, and another account's key was not asked whose the course is.
#[test]
fn a_refusal_of_the_signer_inside_a_question_of_the_vault_keeps_its_word() {
    let said = |stop: Stop| match stop {
        Stop::Pause(word, _) => word.to_string(),
        Stop::Error(e) => format!("error: {e}"),
    };
    let auth = |word: &str| SyncError::Auth(format!("{word}: the messenger refused to sign"));
    let disk = SyncError::Disk(format!("{}: the secret of the identity is missing", code::STORAGE));
    // The doubts of `made_from`.
    for (doubt, pause) in [
        (vault::Doubt::Keys(CloudError::new(code::LOCKED, "")), paused::LOCKED),
        (vault::Doubt::Keys(CloudError::new(code::NO_IDENTITY, "")), paused::NO_IDENTITY),
        (vault::Doubt::Keys(CloudError::new(code::STORAGE, "")), paused::KEY_UNREADABLE),
        (vault::Doubt::Keys(CloudError::new(code::MESSENGER_STOPPED, "")), paused::OFFLINE),
        (vault::Doubt::Storage(auth(code::LOCKED)), paused::LOCKED),
        (vault::Doubt::Storage(auth(code::NO_IDENTITY)), paused::NO_IDENTITY),
        (vault::Doubt::Storage(auth(crate::sync::OTHER_ACCOUNT)), OTHER_ACCOUNT),
        (vault::Doubt::Storage(disk), paused::KEY_UNREADABLE),
        (vault::Doubt::Storage(SyncError::Storage("503".into())), paused::OFFLINE),
        (vault::Doubt::Storage(SyncError::Format("an origin that does not read".into())), paused::OFFLINE),
        (vault::Doubt::Newer, paused::OFFLINE),
    ] {
        let told = format!("{doubt:?}");
        assert_eq!(said(of_doubt(doubt)), pause, "{told}");
    }
    // The look of the vault, as `vault::settle` words a failure of the
    // storage (`vault::storage_error`) and of the signer itself.
    for (failure, pause) in [
        (vault::storage_error(auth(code::LOCKED)), paused::LOCKED),
        (vault::storage_error(auth(code::NO_IDENTITY)), paused::NO_IDENTITY),
        (vault::storage_error(auth(crate::sync::OTHER_ACCOUNT)), OTHER_ACCOUNT),
        (CloudError::new(code::LOCKED, "the lock is closed"), paused::LOCKED),
        (CloudError::new(code::NO_IDENTITY, "no identity"), paused::NO_IDENTITY),
        (vault::storage_error(SyncError::Storage("503".into())), paused::OFFLINE),
        (CloudError::new(code::TRANSPORT, "no network"), paused::OFFLINE),
        // The key of the identity did not read under the signer of the
        // storage: its own pause in the look too (the third review, m7;
        // it waited as `offline` for a network that was there). A disk
        // that is full and a storage that answers `storage: …` are not it.
        (
            vault::storage_error(SyncError::Disk(format!("{}: the secret of the identity is missing", code::STORAGE))),
            paused::KEY_UNREADABLE,
        ),
        (vault::storage_error(SyncError::Disk("no room".into())), paused::OFFLINE),
        (vault::storage_error(SyncError::Storage("storage: 502".into())), paused::OFFLINE),
    ] {
        let told = failure.to_string();
        assert_eq!(said(of_look(failure)), pause, "{told}");
    }
}

/// The way to the hosts of an app from before version 2 of the escrow: it
/// says nothing of what it reads (`x-escrow-reads`).
struct OlderBuild(Arc<dyn veydan_shell::seams::VaultHosts>);

impl veydan_shell::seams::VaultHosts for OlderBuild {
    fn storage_hosts(&self) -> veydan_shell::seams::SeamFuture<'_, Vec<veydan_shell::seams::StorageHost>> {
        self.0.storage_hosts()
    }
    fn send(
        &self,
        mut request: veydan_shell::seams::HttpRequest,
    ) -> veydan_shell::seams::SeamFuture<'_, veydan_shell::seams::HttpResponse> {
        request.headers.retain(|(name, _)| !name.eq_ignore_ascii_case(crate::escrow::READS_HEADER));
        self.0.send(request)
    }
}

/// Row 133 of §11, the guard at the source: the server lets an escrow be
/// replaced or deleted only by an app that reads its version
/// (`spec/vstore.md` §8), and this build says it reads version 2 at every
/// `PUT` and `DELETE` (`HttpEscrowStore`). An app of an older build, which
/// says nothing, is refused `escrow_newer` when it writes its escrow of
/// version 1 — the one that names the vault before — over an escrow of
/// version 2, or deletes it: the escrow that names the vault made anew
/// stays at the host. Before, that write was taken, and the words led to
/// a vault a re-creation deletes.
#[tokio::test]
async fn an_older_build_does_not_write_over_an_escrow_of_version_2() {
    let _turn = TURN.lock().await;
    let fake = crate::fake::Fake::start(2).await;
    fake.add_account();
    let w = World::new().await;
    let a = EscrowOf::holding(&w.a, &fake).await;
    w.start(&w.a, None).await.unwrap();
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    // The escrow of A, as a device that holds the secret of the account
    // writes it: version 2, naming the vault made anew.
    assert!(a.daily(false).await);
    let rk = crate::escrow::load_rk(&w.a.boxed).await.unwrap().expect("the words");
    let address = crate::escrow::address_of_key(&rk).unwrap();
    let read = a.store.get(&rk.escrow_auth().unwrap()).await.unwrap();
    let plain = crate::escrow::open_any(&rk, read).await.unwrap();
    assert_eq!(plain.base.sync.vault_id, c.to_id);
    let second = crate::escrow::Plain::sealed_off(plain.base.clone(), None);
    let sealed = crate::escrow::seal_plain(&rk, &second).await.unwrap();
    assert_eq!(sealed.first(), Some(&2));
    a.store.put(&address, &sealed).await.expect("this build writes version 2 over version 1");

    // The app of an older build on a device with the same words: its
    // daily write of version 1, which names the vault before.
    let older =
        crate::escrow::HttpEscrowStore::new(Arc::new(OlderBuild(fake.vault_hosts())), Arc::new(crate::fake::FixedSigner));
    let mut before = plain.base.clone();
    before.sync.vault_id = w.old.clone();
    let first = crate::escrow::seal(&rk, &before).await.unwrap();
    assert_eq!(first.first(), Some(&1));
    let refused = older.put(&address, &first).await.expect_err("refused");
    assert_eq!(refused.code, crate::escrow::words::ESCROW_NEWER, "{refused}");
    let refused = older.delete(&address).await.expect_err("refused");
    assert_eq!(refused.code, crate::escrow::words::ESCROW_NEWER, "{refused}");
    assert_eq!(a.names().await, c.to_id, "the escrow at the host names the vault made anew");
    assert_eq!(a.store.get(&rk.escrow_auth().unwrap()).await.unwrap(), sealed, "byte for byte");
    // Its reissue: other words, so another address, beside the escrow of
    // version 2. Refused through whichever host of the bucket (the third
    // review, M3: the rule was of the rows of one host), or the new words
    // would lead to the vault before.
    let anew = veydan_recovery::RecoveryKey::generate().unwrap();
    let beside = crate::escrow::address_of_key(&anew).unwrap();
    let reissued = crate::escrow::seal(&anew, &before).await.unwrap();
    let refused = older.put(&beside, &reissued).await.expect_err("refused");
    assert_eq!(refused.code, crate::escrow::words::ESCROW_NEWER, "{refused}");
    assert_eq!(fake.escrows(), vec![address.clone()], "no escrow of the new words");
    // This build reissues: it reads version 2.
    a.store.put(&beside, &crate::escrow::seal_plain(&anew, &second).await.unwrap()).await.expect("a new address by this build");
    assert!(a.store.delete(&beside).await.unwrap());

    // This build reads what stands and writes over it by its own rules.
    a.store.put(&address, &sealed).await.expect("written again by this build");
    assert!(a.store.delete(&address).await.expect("and deleted by it"));
    // With no escrow of version 2 there the older build writes as before.
    older.put(&address, &first).await.expect("version 1 where nothing stands");
    older.put(&address, &first).await.expect("and over version 1");
}

/// Row 133, the flag: it is of the words it was read under and of the
/// account — a reissue (other words, the older build does not know them)
/// and another account's key take it away, and no time does. It is
/// raised only by an escrow of the format of before that names a vault
/// before this device's: one another device wrote that names the vault of
/// this device raises none, and neither does one of version 2 that names
/// the vault before — a build that knows of vaults made anew, which has
/// not seen the pointer yet and moves by itself (m8 of the second
/// review; the first round told `escrow_old_build` of it).
#[tokio::test]
async fn the_flag_of_an_escrow_written_over_is_of_its_words() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    w.start(&w.a, None).await.unwrap();
    w.a.sync().await;
    let bound = w.a.bound().await;
    let db = w.a.db();
    let unknown = "0e".repeat(16);
    let read = |vault_id, version| Some(vault::EscrowRead { vault_id, version });
    // An escrow of another device that names this very vault, or a vault
    // this device knows nothing of.
    vault::note_escrow_read(db, "words-1", read(&bound, 1)).await;
    vault::note_escrow_read(db, "words-1", read(&unknown, 1)).await;
    assert!(vault::escrow_overwritten(db, None).await.is_none());
    // One of this build's format that names the vault before.
    vault::note_escrow_read(db, "words-1", read(&w.old, 2)).await;
    assert!(vault::escrow_overwritten(db, None).await.is_none(), "version 2 is no older build");
    // One of the format of before that names the vault before.
    vault::note_escrow_read(db, "words-1", read(&w.old, 1)).await;
    assert!(vault::escrow_overwritten(db, Some("words-1")).await.is_some());
    assert!(vault::escrow_overwritten(db, Some("words-2")).await.is_none(), "of other words");
    // A look that read nothing new keeps it, whenever it comes.
    vault::note_escrow_read(db, "words-1", None).await;
    vault::note_escrow_read(db, "words-1", read(&bound, 1)).await;
    assert!(vault::escrow_overwritten(db, None).await.is_some());
    // The words in force are other words now.
    vault::note_words(db, Some("words-1")).await;
    assert!(vault::escrow_overwritten(db, None).await.is_some());
    vault::note_words(db, Some("words-2")).await;
    assert!(vault::escrow_overwritten(db, None).await.is_none());
    // Another account's key.
    vault::note_escrow_read(db, "words-2", read(&w.old, 1)).await;
    assert!(w.settle_as_now(&w.a).await.escrow_old_build);
    assert!(vault::escrow_overwritten(db, None).await.is_some());
    let other = tempfile::tempdir().unwrap();
    w.switch_identity(other.path()).await;
    assert!(!w.settle_as_now(&w.a).await.escrow_old_build);
    assert!(vault::escrow_overwritten(db, None).await.is_none());
}

/// Another key came on a device bound on Veydan Cloud (platform-spec 9.9):
/// while its binding is another account's, or the switch of sync is under
/// way, no escrow names the vault of the account before; the escrow of the
/// account the binding is recorded for is written as ever.
#[tokio::test]
async fn no_escrow_names_the_vault_of_the_account_before() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let db = w.b.db();
    w.b.on(config::CLOUD_BACKEND).await;
    let lock = veydan_lock::Lock::new(db.clone());
    let sources = crate::escrow::Sources { lock: &lock, db, signer: &TestSigner, pq: None, api: None, notes: None };
    let params = veydan_recovery::RecoveryParams { k: 0, n: 0, generation: 0 };
    let switching = |e: &CloudError| e.is(crate::escrow::words::ACCOUNT_SWITCHING);
    settings::set(db, config::VAULT_ACCOUNT_KEY, &"cd".repeat(32)).await.unwrap();
    let refused = crate::escrow::gather(&sources, 1, params).await.expect_err("another account's vault");
    assert!(switching(&refused), "{refused}");
    let ours = TestSigner.pubkey().await.unwrap();
    settings::set(db, config::VAULT_ACCOUNT_KEY, &ours).await.unwrap();
    assert!(!crate::escrow::gather(&sources, 1, params).await.is_err_and(|e| switching(&e)), "its own");
    settings::set(db, veydan_sync_host::switch::PENDING_KEY, r#"{"account":"x","at":1}"#).await.unwrap();
    assert!(crate::escrow::gather(&sources, 1, params).await.is_err_and(|e| switching(&e)), "a join owed beside a binding");
    settings::delete(db, veydan_sync_host::switch::PENDING_KEY).await.unwrap();
    settings::set(db, veydan_sync_host::switch::SWITCH_KEY, r#"{"from":"v","account":"x","at":1}"#).await.unwrap();
    assert!(crate::escrow::gather(&sources, 1, params).await.is_err_and(|e| switching(&e)), "a switch begun, the binding not left yet");
    w.b.on("folder").await;
    assert!(!crate::escrow::gather(&sources, 1, params).await.is_err_and(|e| switching(&e)), "a folder is of no account");
    // The binding left and a join owed waits for the person (no vault in the
    // storage, the step skipped): no vault to name, so the switch holds
    // nothing; the escrow says what it lacks, as on any device with no vault.
    w.b.on(config::CLOUD_BACKEND).await;
    veydan_sync_host::join::leave(db, w.b.sync.registry()).await.unwrap();
    settings::set(db, veydan_sync_host::switch::PENDING_KEY, r#"{"account":"x","at":1,"step":"no_vault"}"#).await.unwrap();
    let no_vault = crate::escrow::gather(&sources, 1, params).await.expect_err("no vault");
    assert!(no_vault.is(crate::escrow::words::NO_SYNC_VAULT), "no binding: no vault to name, not a switch: {no_vault}");
}

/// What the status of the device that re-encrypts said at one point of a
/// pass: the stage, the step, the count, and the count of the row.
#[derive(Debug, Clone)]
struct Seen {
    at: Halt,
    stage: String,
    step: Option<String>,
    done: u64,
    total: u64,
    row: u64,
}

/// The status says what the pass does now and counts the objects as they
/// are carried, not at the end of a round: a pass cut off in its first
/// round said «0 of 0» for as long as the next one ran, and a total that
/// counted again every object a round looked at grew with every round. The
/// step goes once the pass ends (QA 2026-12-10, R4-2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_status_tells_each_step_and_counts_while_it_carries() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    // Blobs, which every round lists again, and more files in the logs.
    let binding = config::load_binding(w.a.db()).await.unwrap();
    let vmk = Vmk::from_base64(&binding.vmk_b64).unwrap();
    let old = Engine::with_key(Box::new(LocalDir::new(w.root())), &vmk, &w.old, "device-blobs");
    for n in 0..6 {
        old.put_blob(format!("a blob of the old vault, {n}").as_bytes()).await.unwrap();
    }
    for n in 5..=9 {
        w.b.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
        w.b.sync().await;
    }
    w.a.sync().await;

    let (handle, db) = (tokio::runtime::Handle::current(), w.a.db());
    let seen: Mutex<Vec<Seen>> = Mutex::default();
    let look = |at: Halt| -> bool {
        let (status, row) = tokio::task::block_in_place(|| {
            handle.block_on(async {
                let c = load(db).await.unwrap();
                (status_of(db, c.as_ref(), true).await, c.map(|c| c.done).unwrap_or(0))
            })
        });
        if let Some(m) = status {
            seen.lock().unwrap().push(Seen { at, stage: m.stage, step: m.step, done: m.done, total: m.total, row });
        }
        false
    };
    let status = w.start(&w.a, Some(&look)).await.unwrap();
    assert_eq!(status.stage, stage::SWITCHED, "{status:?}");
    let seen = seen.into_inner().unwrap();
    let step_at = |point: Halt| {
        seen.iter().filter(|s| s.at == point).map(|s| s.step.clone().unwrap_or_default()).collect::<Vec<_>>()
    };
    assert_eq!(step_at(Halt::After(2)), [step::PREPARING], "{seen:#?}");
    assert!(step_at(Halt::After(3)).iter().all(|s| s == step::COPYING), "{seen:#?}");
    assert!(step_at(Halt::After(4)).iter().all(|s| s == step::VERIFYING), "{seen:#?}");
    assert_eq!(step_at(Halt::After(5)), [step::SWITCHING], "{seen:#?}");
    // Every write of the carry is told as copying, and the count moves
    // with them before the first round has saved anything in its row.
    let writes: Vec<&Seen> = seen.iter().filter(|s| matches!(s.at, Halt::Write(_))).collect();
    assert!(writes.len() > 10, "{seen:#?}");
    assert!(writes.iter().all(|s| s.stage == stage::CARRYING && s.step.as_deref() == Some(step::COPYING)), "{seen:#?}");
    let first: Vec<u64> = seen.iter().take_while(|s| s.at != Halt::After(3)).filter(|s| matches!(s.at, Halt::Write(_))).map(|s| s.done).collect();
    assert!(first.windows(2).all(|p| p[0] <= p[1]), "the count never goes back: {first:?}");
    assert!(first.last().is_some_and(|last| *last >= 8), "{first:?}");
    assert!(seen.iter().filter(|s| matches!(s.at, Halt::Write(_))).take(first.len()).all(|s| s.row == 0), "the row waits for the end of the round");
    // Each object once: what the old vault holds is what was carried.
    assert_eq!(status.total, status.done, "{status:?}");
    // About how many there are is told from the first write of the first
    // round, listed before it copied anything, and was what it carried
    // (row 228 of §11).
    assert!(writes.iter().take(first.len()).all(|s| s.total == status.total && s.total >= s.done), "{seen:#?}");
    // The pass is over: no step is told.
    assert_eq!(status.step, None, "{status:?}");
    assert!(settings::get(db, STEP_KEY).await.is_none());
}

/// A pass cut off in the middle of its first round: the status counts
/// what the book holds, though the row of the course says nothing yet.
#[tokio::test]
async fn a_round_cut_off_counts_what_it_carried() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    for n in 5..=9 {
        w.b.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
        w.b.sync().await;
    }
    w.a.sync().await;
    let halt = |at: Halt| at == Halt::Write(6);
    let died = w.start(&w.a, Some(&halt)).await.map_err(word).unwrap_err();
    assert!(died.contains("halted"), "{died}");
    let course = w.a.course().await.unwrap();
    assert_eq!((course.stage.as_str(), course.done), (stage::CARRYING, 0));
    let status = status_of(w.a.db(), Some(&course), true).await.unwrap();
    // Five writes reached the book before the sixth died: the count holds
    // them, a log by the file it was carried up to.
    assert!(status.done >= 5 && status.step.is_none(), "{status:?}");
}

/// The start answers once the course has its row (steps 0 and 1): the
/// carry is the background's, the server is not written yet, and no step
/// is told between the two.
#[tokio::test]
async fn a_start_answers_once_the_course_has_its_row() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let sources = w.a.sources();
    let open = w.opener(&w.a);
    let g = Ground { sources: &sources, boxed: &w.a.boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
    w.a.on(config::CLOUD_BACKEND).await;
    begin_course(&g, &ready(), &every_kind).await.unwrap();
    w.a.on("folder").await;
    let course = w.a.course().await.unwrap();
    assert_eq!(course.stage, stage::MADE);
    assert!(w.catalogues().is_empty(), "nothing is written before the course goes on");
    let status = status_of(w.a.db(), Some(&course), true).await.unwrap();
    assert_eq!((status.stage.as_str(), status.step.as_deref()), (stage::MADE, None), "{status:?}");
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, stage::SWITCHED);
}

/// Another device of the vault that offers the re-encryption hears that
/// one runs on the computer: its look lists the root now and then and the
/// status says `elsewhere`, with no button. Before, only a start or the
/// step of the switch listed it, and Chat offered the button with `move`
/// none (QA 2026-12-10, R4-4).
#[tokio::test]
async fn a_device_that_offers_the_re_encryption_hears_of_one_elsewhere() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let halt = |at: Halt| at == Halt::After(2);
    assert!(w.start(&w.a, Some(&halt)).await.is_err(), "the course of a stands in its catalogue");
    let db = w.b.db();
    let raw = || Some(Box::new(LocalDir::new(w.root())) as Box<dyn Storage>);
    // A device that offers nothing does not list the root.
    look_elsewhere(db, false, raw).await;
    assert!(!elsewhere_flagged(db).await);
    look_elsewhere(db, true, raw).await;
    assert!(elsewhere_flagged(db).await);
    let status = status_of(db, None, true).await.unwrap();
    assert_eq!((status.stage.as_str(), status.elsewhere), ("none", true), "{status:?}");
    // Not oftener than every few minutes.
    settings::delete(db, ELSEWHERE_KEY).await.unwrap();
    look_elsewhere(db, true, raw).await;
    assert!(!elsewhere_flagged(db).await, "listed a moment ago");
    settings::set(db, ELSEWHERE_LOOKED_KEY, &(vault::now() - LOOK_ELSEWHERE_EVERY - 1).to_string()).await.unwrap();
    look_elsewhere(db, true, raw).await;
    assert!(elsewhere_flagged(db).await);

    // Through the look of the status: the last answer offered the button,
    // this one says the course runs elsewhere and offers none.
    settings::delete(db, ELSEWHERE_KEY).await.unwrap();
    settings::delete(db, ELSEWHERE_LOOKED_KEY).await.unwrap();
    let mut kept = w.settle(&w.b).await;
    assert!(kept.course.is_none(), "{kept:?}");
    kept.remedy = Some(vault::remedy::RECREATE.into());
    settings::set_json(db, "cloud_vault_status", &kept).await.unwrap();
    let status = w.settle(&w.b).await;
    assert!(status.course.as_ref().is_some_and(|m| m.elsewhere && m.stage == "none"), "{status:?}");
    assert_eq!(status.remedy, None);
    // What is known without a look says the same.
    let known = vault::known_status(db).await.unwrap();
    assert!(known.course.as_ref().is_some_and(|m| m.elsewhere), "{known:?}");

    // The course of the creator ends: the flag goes at the next look.
    w.cancel(&w.a, false).await.unwrap();
    let status = w.settle(&w.b).await;
    assert!(status.course.is_none(), "{status:?}");
}

/// What is known without a look: the last answer with the course read
/// now; a course that runs here offers no start (R4-5).
#[tokio::test]
async fn the_known_status_reads_the_course_now() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    for n in 5..=8 {
        w.b.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
        w.b.sync().await;
    }
    w.a.sync().await;
    let db = w.a.db();
    let mut kept = w.settle(&w.a).await;
    kept.remedy = Some(vault::remedy::RECREATE.into());
    settings::set_json(db, "cloud_vault_status", &kept).await.unwrap();
    assert_eq!(vault::known_status(db).await.unwrap().remedy.as_deref(), Some(vault::remedy::RECREATE));
    let halt = |at: Halt| at == Halt::Write(3);
    assert!(w.start(&w.a, Some(&halt)).await.is_err());
    let known = vault::known_status(db).await.unwrap();
    let course = known.course.clone().expect("the course");
    assert_eq!(course.stage, stage::CARRYING, "{known:?}");
    assert!(course.done >= 2, "what the book holds: {known:?}");
    assert_eq!(known.remedy, None);
}

// ── RE-2: the old vault, deleted by any device of the account ──────────────

/// The course of `a` switched, both devices moved to `N`, and `a` signed
/// in with another account: its course ended `left`, its keys gone.
async fn mover_gone(w: &World, other: &Path) -> Course {
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    w.a.sync().await;
    assert_eq!(w.b.bound().await, c.to_id, "b moved to the vault made anew");
    w.switch_identity(other).await;
    let status = w.advance(&w.a, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.ended.as_deref()), ("ended", Some(ended::LEFT)), "{status:?}");
    c
}

/// Far past any day of a deletion.
const LATER: u64 = u64::MAX / 2;

/// RE-2 of the QA of 2026-12-10 on iOS: the device that made the vault
/// anew signed in with another account after the switch, and the old
/// vault stayed for good — no other device knew its key or where it lay.
/// Now the record in `N` tells every device of the account; on its day `b`
/// takes the course over: the last tail, the check, the deletion.
#[tokio::test]
async fn the_mover_switches_away_and_another_device_deletes_the_old_vault_on_its_day() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let other = tempfile::tempdir().unwrap();
    let c = mover_gone(&w, other.path()).await;
    // Before its day: told, nothing taken.
    assert!(!w.take_over(&w.b, vault::now()).await.unwrap());
    assert!(w.b.course().await.is_none());
    let status = w.settle(&w.b).await;
    let shown = status.course.clone().expect("the old vault is told");
    assert_eq!(shown.stage, stage::SWITCHED, "{status:?}");
    assert!(shown.delete_at.is_some_and(|at| at >= c.started_at), "{status:?}");
    assert!(status.old_left, "{status:?}");
    assert!(!w.old_objects().is_empty(), "the old vault waits for its day");
    // On its day: taken over and deleted.
    assert!(w.take_over(&w.b, LATER).await.unwrap(), "the course is taken over");
    let taken = w.b.course().await.unwrap();
    assert_eq!((taken.from_id.as_str(), taken.to_id.as_str()), (c.from_id.as_str(), c.to_id.as_str()));
    w.day_of_deletion(&w.b).await;
    let status = w.advance(&w.b, None).await.unwrap();
    assert_eq!(status.stage, "done", "{status:?}");
    assert!(w.b.course().await.is_none());
    assert!(w.old_objects().is_empty(), "the old vault is gone: {:?}", w.old_objects().keys().collect::<Vec<_>>());
    let old = w.bound_engine(&w.b).await.read_old().await.unwrap().unwrap();
    assert!(old.deleted() && old.key.is_none(), "{old:?}");
    assert_eq!(w.in_the_vault(&w.b).await.len(), 4, "every record is in the vault made anew");
    // Every device of the account says it is gone.
    let status = w.settle(&w.b).await;
    assert_eq!(status.course.as_ref().map(|m| m.stage.as_str()), Some(DELETED), "{status:?}");
    assert!(!status.old_left);
}

/// RE-2: two devices on the day of the deletion. The one that claims it
/// deletes; the other stands aside and, once the record says it is done,
/// forgets its course: each object of the old vault is deleted once.
#[tokio::test]
async fn two_devices_at_once_delete_the_old_vault_once() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    assert_eq!(w.start(&w.a, None).await.unwrap().stage, stage::SWITCHED);
    let c = w.a.course().await.unwrap();
    w.a.sync().await;
    w.b.sync().await;
    w.a.sync().await;
    // The creator is still there; `b` comes to the day as well.
    w.day_of_deletion(&w.a).await;
    assert!(w.take_over(&w.b, LATER).await.unwrap());
    w.day_of_deletion(&w.b).await;
    // `b` claims the deletion and is cut after its tail, before the check.
    let halt = |at: Halt| at == Halt::After(8);
    assert!(w.advance(&w.b, Some(&halt)).await.is_err());
    let olds = w.old_objects();
    let deletes = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = deletes.clone();
    let names: std::collections::BTreeSet<String> = olds.keys().cloned().collect();
    *w.before.lock().unwrap() = Some(Arc::new(move |method: &str, key: &str| {
        if method == "DELETE" && names.contains(key) {
            seen.lock().unwrap().push(key.to_string());
        }
    }));
    // The creator stands aside while the claim of `b` stands.
    w.advance(&w.a, None).await.unwrap();
    assert_eq!(w.old_objects(), olds, "nothing of the old vault goes by the creator");
    assert_eq!(w.a.course().await.unwrap().stage, stage::SWITCHED);
    // `b` deletes: its next tail is due on the day again.
    w.day_of_deletion(&w.b).await;
    assert_eq!(w.advance(&w.b, None).await.unwrap().stage, "done");
    assert!(w.old_objects().is_empty());
    // The creator hears it is done and forgets its course.
    w.advance(&w.a, None).await.unwrap();
    assert!(w.a.course().await.is_none());
    let mut once = deletes.lock().unwrap().clone();
    let all = once.len();
    once.dedup();
    assert_eq!((all, once.len()), (olds.len(), olds.len()), "each object deleted once: {once:?}");
    let status = w.settle(&w.a).await;
    assert_eq!(status.course.as_ref().map(|m| m.stage.as_str()), Some(DELETED), "{status:?}");
    assert_eq!(w.root_names().await, c.catalogue);
}

/// RE-2: a deletion cut off goes on. `b` began to delete and the
/// connection was cut; its claim was not renewed within the lease. The
/// creator comes back with the same key: its card says the old copy is
/// deleted by the devices of the account on its day, not that it stays;
/// it takes the deletion over and deletes what is left, with no check of
/// a vault cut short. `b` then forgets its course.
#[tokio::test]
async fn a_deletion_cut_off_is_finished_by_another_device() {
    let _turn = TURN.lock().await;
    let w = World::new().await;
    let other = tempfile::tempdir().unwrap();
    let c = mover_gone(&w, other.path()).await;
    // The same key back on `a`: the course is not its own any more, the
    // old vault is told as the devices of the account delete it.
    w.a.who.other.store(false, Ordering::SeqCst);
    assert!(!w.take_over(&w.a, vault::now()).await.unwrap());
    let status = w.settle(&w.a).await;
    let shown = status.course.clone().expect("the old vault is told");
    assert_eq!((shown.stage.as_str(), shown.ended.as_deref()), (stage::SWITCHED, None), "{status:?}");
    assert!(shown.delete_at.is_some(), "{status:?}");
    // `b` begins to delete on its day and is cut after one object.
    assert!(w.take_over(&w.b, LATER).await.unwrap());
    w.day_of_deletion(&w.b).await;
    let (wall, count) = (w.wall.clone(), Arc::new(Mutex::new(0u32)));
    *w.before.lock().unwrap() = Some(Arc::new(move |method: &str, key: &str| {
        if method == "DELETE" && key.starts_with("devices/") {
            let mut count = count.lock().unwrap();
            *count += 1;
            if *count == 2 {
                *wall.lock().unwrap() = Some("cut");
            }
        }
    }));
    let status = w.advance(&w.b, None).await.unwrap();
    assert_eq!((status.stage.as_str(), status.paused.as_deref()), (stage::DELETING, Some(paused::OFFLINE)), "{status:?}");
    *w.before.lock().unwrap() = None;
    *w.wall.lock().unwrap() = None;
    assert!(!w.old_objects().is_empty(), "cut short");
    // The claim of `b` stands: `a` takes nothing.
    assert!(!w.take_over(&w.a, LATER).await.unwrap());
    // Not renewed within its lease: `a` takes the deletion over.
    let device = config::device_id(w.b.db()).await.unwrap();
    assert!(w.bound_engine(&w.b).await.claim_old(&device, 1, old::CLAIM_LEASE).await.unwrap());
    assert!(w.take_over(&w.a, LATER).await.unwrap());
    assert_eq!(w.a.course().await.unwrap().stage, stage::DELETING, "goes on deleting");
    assert_eq!(w.advance(&w.a, None).await.unwrap().stage, "done");
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys().collect::<Vec<_>>());
    // `b` hears it is done.
    assert_eq!(w.advance(&w.b, None).await.unwrap().stage, "done");
    assert!(w.b.course().await.is_none());
    assert_eq!(w.in_the_vault(&w.a).await.len(), 4);
    assert_eq!(w.root_names().await, c.catalogue);
}
