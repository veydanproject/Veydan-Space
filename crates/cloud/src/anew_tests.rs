// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A vault started anew (internal/cloud-recovery.md 14.13), through the
//! commands of the app: each device is a mock app with the seams the
//! messenger gives it (its signer, its secret, the box of its lock, its
//! way to the hosts), the real client, the real storage of Veydan Cloud
//! (`CloudStorage` over `VaultHosts`) and the real cycles of sync, against
//! the fake server on loopback, which checks every signature and keeps the
//! objects of the account with the time of their last write. No clock is
//! waited for: a test makes the objects older, and moves the clock of the
//! server and the clock of the device.

use super::*;
use crate::fake::{Fake, FixedSigner, MemoryBox};
use crate::recreate::tests::TURN;
use crate::vault::tests::{fake_pq, FakePq, Stand, K1, K2};
use std::any::TypeId;
use std::collections::BTreeMap;
use tauri::test::MockRuntime;
use veydan_core::{db, CmdResult, Directory, Schema};
use veydan_shell::seams::{
    Http, LockBox, PqAccount, SeamFuture, Signer, VaultHosts, WireEvent, SYNC_VAULT_PASSPHRASE,
};
use veydan_sync::Probe;
use veydan_sync_host::{Hooks, Host, Plan, Registry, Step, TableSpec};

/// The secret of the fixed identity of the fake server (`fake::identity_key`).
const NSEC: [u8; 32] = [0x3f; 32];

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

/// The signer of the messenger: it signs as the identity of the fake
/// server and derives the passphrase of before from the same key.
struct Identity;

impl Signer for Identity {
    fn pubkey(&self) -> SeamFuture<'_, String> {
        FixedSigner.pubkey()
    }
    fn nip98<'a>(&'a self, method: &'a str, url: &'a str, payload: Option<[u8; 32]>) -> SeamFuture<'a, WireEvent> {
        FixedSigner.nip98(method, url, payload)
    }
    fn nip98_at<'a>(
        &'a self,
        method: &'a str,
        url: &'a str,
        payload: Option<[u8; 32]>,
        created_at: u64,
    ) -> SeamFuture<'a, WireEvent> {
        FixedSigner.nip98_at(method, url, payload, created_at)
    }
    fn nip44_encrypt<'a>(&'a self, to: &'a str, plaintext: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
        FixedSigner.nip44_encrypt(to, plaintext)
    }
    fn nip44_decrypt<'a>(&'a self, from: &'a str, payload: &'a [u8]) -> SeamFuture<'a, Zeroizing<Vec<u8>>> {
        FixedSigner.nip44_decrypt(from, payload)
    }
    fn export_for_escrow(&self) -> SeamFuture<'_, Zeroizing<[u8; 32]>> {
        Box::pin(async { Ok(Zeroizing::new(NSEC)) })
    }
    fn derive_secret<'a>(&'a self, label: &'a str) -> SeamFuture<'a, Zeroizing<[u8; 32]>> {
        Box::pin(async move {
            match label == SYNC_VAULT_PASSPHRASE {
                true => Ok(rk::sync_vault_classical(&NSEC)),
                false => Err(CloudError::new(code::BAD_REQUEST, "label")),
            }
        })
    }
}

/// One device of the account: the app, its data file, its messenger, the
/// box `cloud` of its lock.
struct Dev {
    app: tauri::App<MockRuntime>,
    db: Pool<Sqlite>,
    pq: Arc<FakePq>,
    boxed: Arc<MemoryBox>,
    _dir: tempfile::TempDir,
}

impl Dev {
    /// On Veydan Cloud, bound to nothing.
    async fn new(fake: &Fake, stand: Stand) -> Dev {
        let dir = tempfile::tempdir().unwrap();
        let schemas = [veydan_core::SCHEMA, LOCK, veydan_sync_host::SCHEMA, recreate::SCHEMA, THINGS];
        let pool = db::open(&dir.path().join(db::DB_FILE), &schemas).await.unwrap();
        let hosts = serde_json::to_string(&[fake.vault_base()]).unwrap();
        for (name, value) in [("sync_backend", config::CLOUD_BACKEND), (config::CLOUD_HOSTS_KEY, hosts.as_str())] {
            settings::set(&pool, name, value).await.unwrap();
        }
        let mut registry = Registry::new();
        registry.add("things", things);
        let sync = SyncManager::new(registry.finish(&PLAN).unwrap());
        sync.mark_ready();
        let app = tauri::test::mock_app();
        app.manage(Core::new(pool.clone(), dir.path().to_owned(), Directory::default()));
        app.manage(sync);
        let (pq, boxed) = (Arc::new(fake_pq(stand)), Arc::new(MemoryBox::default()));
        veydan_shell::provide::<dyn Http, _, _>(app.handle(), fake.http());
        veydan_shell::provide::<dyn Signer, _, _>(app.handle(), Arc::new(Identity));
        veydan_shell::provide::<dyn VaultHosts, _, _>(app.handle(), fake.vault_hosts());
        let seam: Arc<dyn LockBox> = boxed.clone();
        veydan_shell::provide::<dyn LockBox, _, _>(app.handle(), seam);
        let seam: Arc<dyn PqAccount> = pq.clone();
        veydan_shell::provide::<dyn PqAccount, _, _>(app.handle(), seam);
        crate::offer(app.handle());
        Dev { app, db: pool, pq, boxed, _dir: dir }
    }

    fn handle(&self) -> AppHandle<MockRuntime> {
        self.app.handle().clone()
    }

    /// The module `cloud` of the process is the one of this device from
    /// now on, as in its app.
    fn here(&self) {
        crate::sync::register(self.app.handle());
    }

    async fn cycle(&self) -> CmdResult<Vec<String>> {
        self.here();
        let (core, sync) = (self.app.state::<Core>(), self.app.state::<SyncManager>());
        veydan_sync_host::cycle(Host::States(&NoStates), &core, &sync).await
    }

    /// Two cycles: what the first applied or held back, the second sends.
    async fn sync(&self) {
        self.cycle().await.unwrap();
        self.cycle().await.unwrap();
    }

    async fn run(&self, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_string())).execute(&self.db).await.unwrap();
    }

    async fn things(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT id FROM things ORDER BY id").fetch_all(&self.db).await.unwrap()
    }

    async fn bound(&self) -> Option<String> {
        config::load_binding(&self.db).await.map(|b| b.vault_id)
    }

    /// A vault made by this device in the empty storage of the account, as
    /// `sync_create_vault` makes it, and looked at once.
    async fn make_vault(&self) -> String {
        self.here();
        let sources = vault::Sources { db: &self.db, signer: &Identity, pq: Some(self.pq.as_ref()) };
        let make = vault::new_vault(&sources).await.unwrap();
        let device = config::device_id(&self.db).await.unwrap();
        let storage = config::build_storage(&config::load_config(&self.db).await).unwrap();
        let (engine, vmk) = Engine::create_with(storage, &device, make).await.unwrap();
        let id = engine.vault_id().to_string();
        let sync = self.app.state::<SyncManager>();
        veydan_sync_host::join::bind(&self.db, sync.registry(), &id, &vmk).await.unwrap();
        vault::settle_app(self.app.handle()).await.unwrap();
        id
    }

    /// `sync_join_vault`, without a word of the person.
    async fn join(&self) -> CmdResult<bool> {
        self.here();
        let (core, sync) = (self.app.state::<Core>(), self.app.state::<SyncManager>());
        let opener = config::vault_opener_with(&self.db, String::new(), config::Ask::default()).await?;
        veydan_sync_host::join::join_held_with(&Host::States(&NoStates), &core, &sync, &opener, CYCLE_WAIT).await
    }

    async fn leave(&self) {
        let sync = self.app.state::<SyncManager>();
        veydan_sync_host::join::leave(&self.db, sync.registry()).await.unwrap();
    }

    /// `cloud_vault_status`.
    async fn status(&self) -> VaultStatus {
        self.here();
        vault::cloud_vault_status(self.handle()).await.unwrap()
    }

    /// The status of a device a start is offered to: the manifest shown.
    async fn offered(&self) -> String {
        let status = self.status().await;
        let anew = status.anew.clone().unwrap_or_else(|| panic!("no look: {status:?}"));
        assert!(anew.offered, "{status:?}");
        anew.manifest.unwrap()
    }

    /// `cloud_vault_start_anew`.
    async fn start(&self, manifest: &str, no_other_device: bool, words_lost: Option<bool>) -> Result<VaultStatus, CloudError> {
        self.here();
        cloud_vault_start_anew(self.handle(), manifest.to_string(), no_other_device, words_lost).await
    }

    /// `cloud_vault_start_anew_undo`.
    async fn undo(&self, drop_new: Option<bool>) -> Result<VaultStatus, CloudError> {
        self.here();
        cloud_vault_start_anew_undo(self.handle(), drop_new).await
    }

    /// `cloud_vault_start_anew_delete_old`, after a screen that shows what
    /// the status tells now.
    async fn delete_old(&self, confirm: Option<bool>) -> Result<VaultStatus, CloudError> {
        let shown = self.course().await.and_then(|c| c.held).map(|held| held.at);
        self.delete_old_shown(confirm, shown).await
    }

    /// The same, after a screen that showed the reading `read_at`.
    async fn delete_old_shown(&self, confirm: Option<bool>, read_at: Option<u64>) -> Result<VaultStatus, CloudError> {
        self.here();
        cloud_vault_start_anew_delete_old(self.handle(), confirm, read_at).await
    }

    /// The pass of every hour and of every start of the app.
    async fn pass(&self) {
        self.here();
        drive(self.app.handle()).await;
    }

    /// The start of a re-creation of the vault of this device (14.3): its
    /// checks, and its steps as far as they go at once. The time of the
    /// server is the one its usage tells now.
    async fn recreate_start(&self) -> CmdResult<()> {
        self.here();
        recreate::with_ground(self.app.handle(), |g| {
            Box::pin(async move {
                let usage = g.escrow.expect("the server").usage().await.map_err(AppError::other)?;
                let server = recreate::Server {
                    layout: 2,
                    state: AccountState::Free,
                    pools: vec![("text".into(), 10, 100), ("files".into(), 40, 100)],
                    total: None,
                    as_of: usage.as_of,
                };
                recreate::start(g, &server, &|_: &str| true).await.map(|_| ())
            })
        })
        .await
    }

    /// The re-creation begun goes to its end: the vault before is gone, the
    /// root points to the catalogue of the new one.
    async fn recreate_end(&self) {
        self.sync().await;
        sqlx::query("UPDATE cloud_vault_move SET delete_at = 1, tail_at = 0").execute(&self.db).await.unwrap();
        let done = recreate::with_ground(self.app.handle(), |g| Box::pin(recreate::advance(g))).await.expect("step 9");
        assert_eq!(done.stage, "done", "{done:?}");
    }

    /// The vault of this device is made anew by it (14.3), to the end.
    async fn recreate(&self) {
        self.recreate_start().await.expect("the re-creation");
        self.recreate_end().await;
    }

    /// [`Self::recreate`] by a build of before, which makes a vault anew
    /// also while the vault it was started anew in place of waits.
    async fn recreate_as_before(&self) {
        let _build = BuildBefore::on();
        self.recreate().await;
    }

    async fn course(&self) -> Option<Course> {
        load(&self.db).await.ok().flatten()
    }

    /// Minutes later: the listing a look of the status kept is too old to
    /// go by.
    async fn later(&self) {
        let mut look: Look = settings::get_json(&self.db, LOOK_KEY).await.expect("a look");
        if let Some(listed) = look.listed.as_mut() {
            listed.at -= LISTED_FOR + 1;
        }
        settings::set_json(&self.db, LOOK_KEY, &look).await.unwrap();
    }

    /// The object this device writes into a vault that was replaced.
    async fn mark(&self) -> String {
        format!("devices/{}/{MARK}", config::device_id(&self.db).await.unwrap())
    }
}

/// The devices of a test start a re-creation as a build of before does
/// (`recreate::BUILD_BEFORE`); as this build again when it is dropped.
struct BuildBefore;

impl BuildBefore {
    fn on() -> BuildBefore {
        recreate::BUILD_BEFORE.store(true, std::sync::atomic::Ordering::SeqCst);
        BuildBefore
    }
}

impl Drop for BuildBefore {
    fn drop(&mut self) {
        recreate::BUILD_BEFORE.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The clock of the devices of a test runs ahead of the clock of this
/// machine; right again when the test ends.
struct DeviceClock;

impl DeviceClock {
    /// `secs` ahead of this machine (behind when negative) from now on.
    fn ahead(secs: i64) -> DeviceClock {
        CLOCK_AHEAD.store(secs, std::sync::atomic::Ordering::SeqCst);
        DeviceClock
    }
}

impl Drop for DeviceClock {
    fn drop(&mut self) {
        CLOCK_AHEAD.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Seven days and a minute.
const WEEK: u64 = 7 * DAY + 60;

/// The account: a vault made by `a` in the storage of the fake server,
/// four things in it, written two days ago.
struct World {
    fake: Arc<Fake>,
    a: Dev,
    old: String,
}

impl World {
    /// `stand`: how `a` stands to the secret when it makes the vault.
    async fn new(stand: Stand) -> World {
        let fake = Arc::new(Fake::start(2).await);
        fake.add_account();
        fake.set_layout(2);
        let a = Dev::new(&fake, stand).await;
        let old = a.make_vault().await;
        for n in 1..=4 {
            a.run(&format!("INSERT INTO things (id, name) VALUES ('t-{n}', 'thing {n}')")).await;
        }
        a.sync().await;
        fake.age_objects(2 * DAY);
        World { fake, a, old }
    }

    /// A device of the account that holds the secret of a later generation
    /// and never had the key of the vault: its join is refused, as today.
    async fn stuck(&self) -> Dev {
        let s = Dev::new(&self.fake, Stand::Secret(2, K2)).await;
        let refused = s.join().await.expect_err("no key of this device opens the vault");
        assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
        assert_eq!(s.status().await.why_not.as_deref(), Some("other_secret"));
        s
    }

    /// The objects of the old vault where it lives at the root: all but
    /// the manifest of the root and the catalogues.
    fn old_objects(&self) -> BTreeMap<String, Vec<u8>> {
        self.fake.objects().into_iter().filter(|(key, _)| key != MANIFEST_KEY && !key.starts_with("v2-")).collect()
    }

    /// The objects under the catalogue `id`.
    fn in_catalogue(&self, id: &str) -> BTreeMap<String, Vec<u8>> {
        let prefix = format!("{}/", catalogue_of(id));
        self.fake.objects().into_iter().filter(|(key, _)| key.starts_with(&prefix)).collect()
    }

    /// The vault the manifest of the root names.
    /// Seven days and a minute pass, on the clock of the server and on the
    /// clock of the devices: the day of the deletion of a start made now.
    fn week_later(&self) -> DeviceClock {
        self.fake.skew_clock(WEEK as i64);
        DeviceClock::ahead(WEEK as i64)
    }

    /// The listings of whole vaults the server has answered: of the
    /// objects of the old vault with their times, and of every catalogue.
    fn listings(&self) -> usize {
        self.fake.log().iter().filter(|line| line.contains("&modified=1") || line.ends_with("/v1/o?prefix=v2-")).count()
    }

    fn root_names(&self) -> String {
        let bytes = self.fake.objects().remove(MANIFEST_KEY).expect("a root");
        Manifest::from_json(&bytes).unwrap().vault_id
    }

    /// The vault is made anew by the device that has its key (14.3), and
    /// the vault before goes on its day: the root points to a catalogue
    /// with the vault of the account, written two days ago. Returns its id
    /// and its catalogue.
    async fn made_anew(&self) -> (String, String) {
        let w = self;
        w.a.recreate().await;
        let old = w.a.bound().await.unwrap();
        let old_root = config::load_root(&w.a.db).await;
        assert!(!old_root.is_empty() && w.old_objects().is_empty());
        assert_eq!(w.root_names(), old_root);
        w.fake.age_objects(2 * DAY);
        (old, old_root)
    }

    /// A start by `s` is refused with `word`: nothing of the storage
    /// changed and no course stands.
    async fn refused(&self, s: &Dev, manifest: &str, word: &str) -> VaultStatus {
        let before = self.fake.objects();
        let refusal = s.start(manifest, true, Some(true)).await.expect_err("a start that must not be made");
        assert_eq!(refusal.code, word, "{refusal}");
        assert_eq!(self.fake.objects(), before, "a refused start writes nothing");
        assert!(s.course().await.is_none(), "a refused start leaves no course");
        assert!(s.bound().await.is_none() || word == words::VAULT_OPENS);
        s.status().await
    }
}

/// What a test does at a step of a start, as another device or a death
/// would; gone when the test ends.
struct Hooked;

impl Hooked {
    fn at(hook: impl Fn(u8) -> bool + Send + Sync + 'static) -> Hooked {
        *HOOK.lock().unwrap() = Some(Box::new(hook));
        Hooked
    }
}

impl Drop for Hooked {
    fn drop(&mut self) {
        *HOOK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// A manifest of a vault nobody of this world has the key of.
async fn foreign_manifest(id: &str) -> Vec<u8> {
    let id = id.to_string();
    let (manifest, _) = tokio::task::spawn_blocking(move || Manifest::create_with_id(&id, "nobody knows this passphrase"))
        .await
        .unwrap()
        .unwrap();
    manifest.to_json().unwrap()
}

/// Row 136: the account whose vault nothing opens was stuck — a join
/// refused with `vault_other_secret`, a create refused over the manifest
/// that is there. Now the device is offered a start anew, makes it on the
/// words of the person, and syncs into a new vault; the old one is whole
/// for seven days and then goes — its objects alone, never the pointer,
/// the new vault or an escrow.
#[tokio::test]
async fn a_vault_nothing_opens_is_started_anew_and_the_old_one_goes_on_its_day() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    // An escrow of the twelve words of another device, whose words are lost.
    w.fake.usage_escrow(Some(1));
    let s = w.stuck().await;
    s.run("INSERT INTO things (id, name) VALUES ('s-1', 'made on the new device')").await;
    let status = s.status().await;
    let anew = status.anew.clone().expect("the look of a device a join refused");
    assert_eq!((anew.stage.as_str(), anew.offered, anew.why_not.clone()), (stage::NONE, true, None), "{status:?}");
    assert_eq!(anew.escrow.as_deref(), Some("stands"), "{status:?}");
    assert!(anew.last_write_at.is_some_and(|at| at > 0), "{status:?}");
    let manifest = anew.manifest.unwrap();
    let (before, old_root) = (w.old_objects(), w.fake.objects().remove(MANIFEST_KEY).unwrap());
    assert!(!before.is_empty());

    let status = s.start(&manifest, true, Some(true)).await.expect("the start");
    let c = s.course().await.expect("the course");
    assert_eq!((c.stage.as_str(), c.old_id.as_str(), c.old_root.as_str()), (stage::SWITCHED, w.old.as_str(), ""));
    assert_eq!(c.root_before().as_ref(), Some(&old_root), "the root of before is kept for an undo");
    assert_eq!(c.delete_at, c.switched_at + recreate::KEEP_OLD.as_secs());
    assert!(c.switched_server > 0, "the switch is dated by the server too");
    assert!(status.opens && status.closed, "{status:?}");
    let anew = status.anew.clone().expect("the course in the status");
    assert_eq!((anew.stage.as_str(), anew.old_left, anew.can_undo), (stage::SWITCHED, true, true), "{status:?}");
    // The root points to the new vault, this device is bound to it, and
    // the old vault is whole.
    assert_eq!(w.root_names(), c.catalogue);
    assert_eq!(s.bound().await.as_deref(), Some(c.to_id.as_str()));
    assert_eq!(config::load_root(&s.db).await, c.catalogue);
    assert_eq!(w.old_objects(), before, "nothing of the old vault was touched");
    // The origin of the new vault: born, sealed, and it names the old one.
    let vmk = Vmk::from_base64(&config::load_binding(&s.db).await.unwrap().vmk_b64).unwrap();
    let raw: Arc<dyn Storage> = Arc::from(config::build_storage(&config::load_config(&s.db).await).unwrap());
    let there = recreate::rooted(&raw, &c.catalogue).ok().unwrap();
    let born = Engine::origin_in(there.as_ref(), &vmk, &c.to_id).await.unwrap().expect("an origin");
    assert_eq!((born.kind.as_str(), born.seal.is_some()), (origin::kind::BORN, true));
    assert_eq!(born.replaced.as_ref().map(|r| r.vault_id.as_str()), Some(w.old.as_str()));
    // The root of before lies in the new vault too, where every device of
    // it reads it: the device that made the start is not its only keeper.
    let kept = born.replaced.as_ref().and_then(|r| r.root_before.clone()).expect("the root of before");
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(kept).unwrap(), old_root);
    assert!(born.from.is_none(), "nothing was carried: the old vault is no ancestor");

    // What the device holds goes into the new vault; what was only in the
    // old one is not there.
    s.sync().await;
    let d = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    d.join().await.expect("a holder joins the new vault by the secret");
    d.sync().await;
    assert_eq!(d.things().await, ["s-1"]);

    // Before its day the old vault stays.
    s.pass().await;
    assert_eq!(w.old_objects(), before);
    // On its day it goes: its objects alone.
    let new_vault = w.in_catalogue(&c.catalogue);
    let (escrows, pointer) = (w.fake.escrows(), w.fake.objects().remove(MANIFEST_KEY).unwrap());
    let _clock = w.week_later();
    s.pass().await;
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert_eq!(w.in_catalogue(&c.catalogue), new_vault, "the new vault is whole");
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), pointer, "the pointer stays");
    assert_eq!(w.fake.objects().len(), new_vault.len() + 1, "nothing else is in the storage");
    assert_eq!(w.fake.escrows(), escrows, "no escrow is touched");
    assert!(s.course().await.is_none(), "the course is over");
    assert!(s.boxed.get(KEY_NEW).await.unwrap().is_none());
    let status = s.status().await;
    assert!(status.opens && status.anew.is_none(), "{status:?}");
    s.sync().await;
}

/// A device that is bound to a vault has its key, whatever its secret is
/// now: nothing is started anew from it — also when the manifest no longer
/// opens with what it holds (the secret of the account changed, and the
/// vault was not wrapped again yet).
#[tokio::test]
async fn a_device_bound_to_the_vault_starts_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let root = Manifest::from_json(&w.fake.objects().remove(MANIFEST_KEY).unwrap()).unwrap();
    let shown = hex(&vault::manifest_sha256(&root));
    w.refused(&w.a, &shown, words::VAULT_OPENS).await;
    assert_eq!(w.a.bound().await.as_deref(), Some(w.old.as_str()));
    assert!(settings::get(&w.a.db, LOOK_KEY).await.is_none(), "a bound device keeps no look");
}

/// A device that is to be confirmed does not hold the secret of the
/// account: a holder may still open the vault, and this device asks it.
#[tokio::test]
async fn a_device_to_be_confirmed_starts_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    // A reset made elsewhere since: the relays name another secret.
    s.pq.set(Stand::Secret(2, K2), Some(Stand::Unconfirmed(3)));
    let status = w.refused(&s, &manifest, vault::words::NEEDS_CONFIRM).await;
    assert_eq!(status.anew.as_ref().map(|a| a.offered), Some(false), "{status:?}");
    // The relays name a later secret than the one this device holds: its
    // key is not the key of the account now.
    s.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(3, K1)));
    w.refused(&s, &manifest, vault::words::NEEDS_CONFIRM).await;
    // The secret of the account again: offered.
    s.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    assert_eq!(s.offered().await, manifest);
}

/// The relays are silent: whether this device still holds the secret of
/// the account is not known now, and nothing is started on a belief.
#[tokio::test]
async fn silent_relays_start_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    s.pq.look_fails.store(true, std::sync::atomic::Ordering::SeqCst);
    let status = w.refused(&s, &manifest, vault::words::RELAYS_UNREACHABLE).await;
    let anew = status.anew.expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(vault::words::RELAYS_UNREACHABLE)));
}

/// A storage that does not answer tells nothing of the vault: a start is
/// refused, never taken for «nothing opens it».
#[tokio::test]
async fn a_storage_that_does_not_answer_starts_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    w.fake.fail_objects(Some(500));
    let before = w.fake.objects();
    let refusal = s.start(&manifest, true, Some(true)).await.expect_err("unread");
    assert_eq!(refusal.code, crate::escrow::words::VAULT_UNREACHABLE, "{refusal}");
    assert_eq!(w.fake.objects(), before);
    assert!(s.course().await.is_none());
    let anew = s.status().await.anew.expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(crate::escrow::words::VAULT_UNREACHABLE)));
    // It answers again: offered as before.
    w.fake.fail_objects(None);
    assert_eq!(s.offered().await, manifest);
    // A root that points to a catalogue without its manifest (a write cut
    // off, a listing that lags) is no vault at the root: nothing is told
    // of it, and nothing started.
    let (old_root, torn) = (w.fake.objects().remove(MANIFEST_KEY).unwrap(), Manifest::new_vault_id());
    w.fake.put_object(MANIFEST_KEY, &foreign_manifest(&torn).await);
    w.fake.put_object(&format!("{}/devices/x/0000000001.log", catalogue_of(&torn)), b"x");
    w.fake.age_objects(2 * DAY);
    let shown = hex(&vault::manifest_sha256(&Manifest::from_json(&w.fake.objects().remove(MANIFEST_KEY).unwrap()).unwrap()));
    w.refused(&s, &shown, crate::escrow::words::VAULT_UNREACHABLE).await;
    // A storage without a vault has nothing to start anew.
    w.fake.remove_object(&format!("{}/devices/x/0000000001.log", catalogue_of(&torn)));
    w.fake.remove_object(MANIFEST_KEY);
    w.refused(&s, &manifest, words::NO_VAULT).await;
    w.fake.put_object(MANIFEST_KEY, &old_root);
    w.fake.age_objects(2 * DAY);
    assert_eq!(s.offered().await, manifest);
}

/// The vault in the storage is not the one the person was shown (another
/// device wrapped it again, or made one in its place): the word given for
/// the other one starts nothing.
#[tokio::test]
async fn another_manifest_than_the_one_shown_starts_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    w.fake.put_object(MANIFEST_KEY, &foreign_manifest(&Manifest::new_vault_id()).await);
    w.fake.age_objects(2 * DAY);
    w.refused(&s, &manifest, words::CHANGED).await;
}

/// A vault that opens with the key of the identity alone is not lost: it
/// is joined on the person's word (`vault_downgraded`), never replaced.
#[tokio::test]
async fn a_vault_the_passphrase_of_before_opens_is_not_started_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::None).await;
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    let refused = s.join().await.expect_err("a join that needs the person's word");
    assert!(refused.to_string().contains(vault::words::DOWNGRADED), "{refused}");
    let shown = s.status().await.refused_manifest.expect("the manifest refused");
    w.refused(&s, &shown, vault::words::DOWNGRADED).await;
}

/// A key this device keeps opens the vault — one below the floor of a
/// leak, which a join never tries: the data can still be read with what
/// is on this device, and nothing is started anew over it.
#[tokio::test]
async fn a_vault_a_kept_key_opens_is_not_started_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    s.pq.earlier.lock().unwrap().push((1, K1));
    s.pq.leak(Some(2));
    let refused = s.join().await.expect_err("a key below the floor is not tried by a join");
    assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
    let status = s.status().await;
    let anew = status.anew.clone().expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(words::VAULT_OPENS_LEAKED)), "{status:?}");
    let manifest = anew.manifest.unwrap();
    w.refused(&s, &manifest, words::VAULT_OPENS_LEAKED).await;
    // The same key above the floor (no reset for a leak was made here): a
    // join tries it, and the word is the one of a vault that opens.
    s.pq.leak(None);
    w.refused(&s, &manifest, words::VAULT_OPENS).await;
}

/// Another catalogue lies in the root: a device that has the key of the
/// vault is making it anew. Nothing is started over its work.
#[tokio::test]
async fn a_re_creation_of_another_device_starts_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    let other = Manifest::new_vault_id();
    w.fake.put_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)), &foreign_manifest(&Manifest::new_vault_id()).await);
    w.fake.age_objects(2 * DAY);
    // A start lists whatever the look of a moment ago found: refused, and
    // the status says so from then on.
    let status = w.refused(&s, &manifest, recreate::words::ELSEWHERE).await;
    let anew = status.anew.clone().expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(recreate::words::ELSEWHERE)), "{status:?}");
    // And a look finds the catalogue by itself, minutes after the one
    // that found none.
    let t = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    w.fake.remove_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)));
    t.join().await.expect_err("no key of this device opens the vault");
    assert_eq!(t.offered().await, manifest);
    w.fake.put_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)), &foreign_manifest(&Manifest::new_vault_id()).await);
    w.fake.age_objects(2 * DAY);
    assert_eq!(t.offered().await, manifest, "the look of these minutes goes by the listing before");
    t.later().await;
    let status = t.status().await;
    let anew = status.anew.clone().expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(recreate::words::ELSEWHERE)), "{status:?}");
}

/// The twelve words kept on this device open an escrow with the key of
/// the vault: the vault is restored with them, not replaced.
#[tokio::test]
async fn words_that_open_the_vault_start_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    // The device that made the vault issued the words and wrote its escrow.
    let words = veydan_recovery::RecoveryKey::generate().unwrap();
    crate::escrow::save_rk(w.a.boxed.as_ref(), &words, 1).await.unwrap();
    let store = crate::escrow::HttpEscrowStore::new(w.fake.vault_hosts(), Arc::new(Identity));
    let lock = veydan_lock::Lock::new(w.a.db.clone());
    let sources = crate::escrow::Sources { lock: &lock, db: &w.a.db, signer: &Identity, pq: None, api: None, notes: None };
    w.a.here();
    assert!(crate::overwritten::refresh(&sources, &store, w.a.boxed.as_ref(), true).await.unwrap());
    assert_eq!(w.fake.escrows().len(), 1);
    // The device that cannot open the vault keeps the same words.
    let s = w.stuck().await;
    crate::escrow::save_rk(s.boxed.as_ref(), &words, 1).await.unwrap();
    let status = s.status().await;
    let anew = status.anew.clone().expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(words::WORDS_OPEN)), "{status:?}");
    w.refused(&s, &anew.manifest.unwrap(), words::WORDS_OPEN).await;
}

/// An escrow of the twelve words of the account stands, and the words are
/// not on this device: nothing is started until the person says that they
/// are lost.
#[tokio::test]
async fn an_escrow_whose_words_are_not_said_lost_starts_nothing_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    w.fake.usage_escrow(Some(1));
    let s = w.stuck().await;
    let manifest = s.offered().await;
    let before = w.fake.objects();
    for words_lost in [None, Some(false)] {
        let refusal = s.start(&manifest, true, words_lost).await.expect_err("the words are not said lost");
        assert_eq!(refusal.code, words::WORDS_UNSAID, "{refusal}");
    }
    assert_eq!(w.fake.objects(), before);
    assert!(s.course().await.is_none() && s.bound().await.is_none());
    // No escrow at all: the word is not asked for.
    w.fake.drop_escrows();
    w.fake.reconcile();
    let status = s.status().await;
    assert_eq!(status.anew.as_ref().and_then(|a| a.escrow.as_deref()), Some("none"), "{status:?}");
    s.start(&manifest, true, None).await.expect("a start without the word of the words");
}

/// An object of the vault was written within the last day: another device
/// still syncs it, and this one is to be confirmed from that one.
#[tokio::test]
async fn a_vault_written_within_the_last_day_is_not_started_anew() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    // The other device of the account syncs.
    w.a.run("INSERT INTO things (id, name) VALUES ('t-5', 'written today')").await;
    w.a.sync().await;
    let status = w.refused(&s, &manifest, words::IN_USE).await;
    let anew = status.anew.expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(words::IN_USE)));
    let last = anew.last_write_at.expect("the storage tells when");
    assert!(last + DAY > vault::now(), "{last}");
    // A day later nobody wrote: offered.
    w.fake.age_objects(DAY + 60);
    s.later().await;
    assert_eq!(s.offered().await, manifest);
}

/// The logs and names a move carried into the vault for the devices that
/// left the vault before it are written by the move, never by a device
/// that syncs: written today, they do not hold the offer. Any other object
/// of the same moment does.
#[tokio::test]
async fn the_logs_carried_on_a_move_do_not_hold_the_offer() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    w.fake.age_objects(DAY + 60);
    s.later().await;
    let carried = format!("devices/{}0123456789abcdef", veydan_sync::carry::CARRIED_PREFIX);
    w.fake.put_object(&format!("{carried}/log/00000001.bin"), b"a sealed log");
    w.fake.put_object(&format!("{carried}/name.bin"), b"a sealed name");
    assert_eq!(s.offered().await, manifest);
    s.later().await;
    w.fake.put_object("devices/0123456789abcdef/log/00000001.bin", b"a sealed log");
    w.refused(&s, &manifest, words::IN_USE).await;
}

/// The status of a device that waits before its vault is asked often: it
/// goes by the listing of the look before for some minutes, and does not
/// list every object of the vault at each call. A start lists whatever a
/// look kept: what was written since the look stops it.
#[tokio::test]
async fn a_status_asked_again_does_not_list_the_old_vault_again() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    let listed = w.listings();
    assert!(listed > 0, "the first look lists the vault");
    for _ in 0..3 {
        assert_eq!(s.offered().await, manifest);
    }
    assert_eq!(w.listings(), listed, "{:?}", w.fake.log());
    // The other device of the account syncs: the looks of these minutes do
    // not see it, a start does.
    w.a.run("INSERT INTO things (id, name) VALUES ('t-5', 'written after the look')").await;
    w.a.sync().await;
    let listed = w.listings();
    assert_eq!(s.offered().await, manifest);
    assert_eq!(w.listings(), listed);
    let refusal = s.start(&manifest, true, Some(true)).await.expect_err("the vault is in use");
    assert_eq!(refusal.code, words::IN_USE, "{refusal}");
    assert!(w.listings() > listed, "a start lists");
    // Minutes later a look lists again.
    w.fake.age_objects(2 * DAY);
    s.later().await;
    let listed = w.listings();
    assert_eq!(s.offered().await, manifest);
    assert!(w.listings() > listed);
    // A root that changed is no root the listing was made under.
    let listed = w.listings();
    w.fake.put_object(MANIFEST_KEY, &foreign_manifest(&w.old).await);
    let _ = s.status().await;
    assert!(w.listings() > listed, "another root: listed again");
}

/// A host that tells no times: the vault is watched, its objects must stay
/// the same for a day, and a change is a device that still syncs.
#[tokio::test]
async fn a_storage_without_times_is_watched_for_a_day() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    w.fake.undated_objects(true);
    let s = w.stuck().await;
    let status = s.status().await;
    let anew = status.anew.clone().expect("the look");
    assert_eq!((anew.offered, anew.why_not.as_deref()), (false, Some(words::WATCHING)), "{status:?}");
    assert!(anew.watch_until.is_some_and(|until| until > vault::now()), "{status:?}");
    let manifest = anew.manifest.unwrap();
    w.refused(&s, &manifest, words::WATCHING).await;
    // The other device writes: in use, and the watch begins again.
    w.a.run("INSERT INTO things (id, name) VALUES ('t-5', 'written meanwhile')").await;
    w.a.sync().await;
    w.refused(&s, &manifest, words::IN_USE).await;
    w.refused(&s, &manifest, words::WATCHING).await;
    // A day of the same names.
    let mut watched: Watched = settings::get_json(&s.db, SEEN_KEY).await.unwrap();
    watched.since -= DAY + 60;
    settings::set_json(&s.db, SEEN_KEY, &watched).await.unwrap();
    assert_eq!(s.offered().await, manifest);
    s.start(&manifest, true, None).await.expect("the start after the watch");
}

/// Without the person's word that no other device is left nothing is
/// started; and what stands on the device or the server against a start
/// is told with its word.
#[tokio::test]
async fn a_start_needs_the_word_of_the_person_and_a_free_device() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    let before = w.fake.objects();
    let refusal = s.start(&manifest, false, Some(true)).await.expect_err("no word");
    assert_eq!(refusal.code, words::WORD_MISSING, "{refusal}");
    // A restore waits on this device.
    settings::set(&s.db, crate::restore::RESTORE_PENDING, "an address").await.unwrap();
    w.refused(&s, &manifest, words::RESTORE_PENDING).await;
    settings::delete(&s.db, crate::restore::RESTORE_PENDING).await.unwrap();
    // The box keeps a key of a re-creation.
    s.boxed.put(recreate::KEY_TO, &[7u8; 32]).await.unwrap();
    w.refused(&s, &manifest, recreate::words::RUNNING).await;
    s.boxed.delete(recreate::KEY_TO).await.unwrap();
    // The lock is closed.
    s.boxed.close();
    let refusal = s.start(&manifest, true, Some(true)).await.expect_err("a closed lock");
    assert_eq!(refusal.code, code::LOCKED, "{refusal}");
    assert_eq!(w.fake.objects(), before);
    assert!(s.course().await.is_none());
    // An older server.
    let s2 = w.stuck().await;
    w.fake.set_layout(0);
    w.refused(&s2, &manifest, recreate::words::SERVER_NOT_READY).await;
    w.fake.set_layout(2);
    // An account that takes no writes.
    for state in ["grace", "suspended"] {
        w.fake.set_usage_state(Some(state));
        w.refused(&s2, &manifest, recreate::words::READ_ONLY).await;
    }
    w.fake.set_usage_state(None);
    // An account without a secret has nothing to start anew.
    s2.pq.set(Stand::None, Some(Stand::None));
    w.refused(&s2, &manifest, words::NOT_PROTECTED).await;
}

/// The start is taken back on the device that made it: the root is the
/// very one of before, the new vault goes, the device is bound to nothing
/// and keeps what it holds — and a device that has the key of the old
/// vault syncs it as before, and opens it for the others.
#[tokio::test]
async fn a_start_is_taken_back_and_the_old_vault_is_the_vault_again() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    assert_eq!(s.undo(None).await.expect_err("nothing to take back").code, words::NONE);
    s.run("INSERT INTO things (id, name) VALUES ('s-1', 'made on the new device')").await;
    let manifest = s.offered().await;
    let (before, old_root) = (w.old_objects(), w.fake.objects().remove(MANIFEST_KEY).unwrap());
    s.start(&manifest, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    s.sync().await;
    // Another device joined the new vault and wrote into it: taken back
    // only on the person's word.
    let d = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    d.join().await.unwrap();
    d.run("INSERT INTO things (id, name) VALUES ('d-1', 'made on a third device')").await;
    d.sync().await;
    let joined = w.fake.objects();
    let refusal = s.undo(None).await.expect_err("another device wrote there");
    assert_eq!(refusal.code, words::JOINED, "{refusal}");
    assert_eq!(w.fake.objects(), joined);
    assert!(s.course().await.is_some());

    let status = s.undo(Some(true)).await.expect("the undo");
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), old_root, "the root of before, byte for byte");
    assert_eq!(w.old_objects(), before, "the old vault as it was");
    assert!(w.in_catalogue(&c.catalogue).is_empty(), "the new vault is gone");
    assert_eq!(w.fake.objects().len(), before.len() + 1);
    assert!(s.course().await.is_none() && s.bound().await.is_none());
    assert!(s.boxed.get(KEY_NEW).await.unwrap().is_none());
    assert_eq!(s.things().await, ["s-1"], "what the device holds stays on it");
    assert!(!status.opens, "{status:?}");
    // The root this device put back is no write of another device: the
    // start is offered again at once.
    assert_eq!(s.offered().await, manifest);

    // The device that has the key was found after all: it syncs its vault
    // as before, is confirmed, wraps the vault under the secret of now —
    // and the device that was stuck joins it, with everything in it.
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.a.sync().await;
    let status = w.a.status().await;
    assert!(status.opens, "{status:?}");
    s.join().await.expect("the vault opens with the secret of the account now");
    s.sync().await;
    assert_eq!(s.things().await, ["s-1", "t-1", "t-2", "t-3", "t-4"]);
}

/// The vault started anew is itself replaced by a start of another device
/// (which holds only the secret of now, and cannot open it), and the root
/// names that third vault. The first starter, which is confirmed since
/// and opens all three, takes nothing back: its vault is the one the
/// second start keeps for its seven days, and an undo here removed it.
#[tokio::test]
async fn a_start_replaced_by_another_start_is_not_taken_back() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.run("INSERT INTO things (id, name) VALUES ('s-1', 'only in the vault of the first start')").await;
    s.start(&s.offered().await, true, None).await.expect("the first start");
    let c = s.course().await.unwrap();
    s.sync().await;
    w.fake.age_objects(2 * DAY);
    // The secret of the account was reset since; the second device holds
    // the secret of now alone.
    let s2 = Dev::new(&w.fake, Stand::Secret(3, K1)).await;
    let refused = s2.join().await.expect_err("the vault of the first start does not open with the secret of now");
    assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
    s2.start(&s2.offered().await, true, None).await.expect("the second start");
    let c2 = s2.course().await.unwrap();
    assert_eq!((c2.old_id.as_str(), c2.old_root.as_str()), (c.to_id.as_str(), c.catalogue.as_str()));
    assert_eq!(w.root_names(), c2.catalogue);
    // The first starter is confirmed: it holds the secret of now and the
    // one before.
    s.pq.set(Stand::Secret(3, K1), Some(Stand::Secret(3, K1)));
    s.pq.earlier.lock().unwrap().push((2, K2));
    let (storage, first) = (w.fake.objects(), w.in_catalogue(&c.catalogue));
    assert!(!first.is_empty());
    for drop_new in [None, Some(true)] {
        let refusal = s.undo(drop_new).await.expect_err("the root names a vault started anew in place of this one");
        assert_eq!(refusal.code, words::SUPERSEDED, "{refusal}");
        assert_eq!(w.fake.objects(), storage, "nothing is written, nothing removed");
    }
    assert_eq!(w.in_catalogue(&c.catalogue), first, "the vault the second start keeps is whole");
    assert_eq!(s.course().await.map(|now| now.to_id), Some(c.to_id.clone()));
    assert_eq!(s.bound().await.as_deref(), Some(c.to_id.as_str()));
    // The second starter takes its start back: the vault of the first is
    // the vault of the account again.
    s2.undo(Some(true)).await.expect("the undo of the second start");
    assert_eq!(w.root_names(), c.catalogue);
    assert_eq!(w.in_catalogue(&c.catalogue), first);
}

/// Once the deletion of the old vault began there is nothing to take back.
#[tokio::test]
async fn a_start_is_not_taken_back_once_the_deletion_began() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let mut c = s.course().await.unwrap();
    c.stage = stage::DELETING.into();
    save(&s.db, &c).await.ok().unwrap();
    let before = w.fake.objects();
    assert_eq!(s.undo(Some(true)).await.expect_err("too late").code, words::DELETING);
    assert_eq!(w.fake.objects(), before);
}

/// Two devices that cannot open the vault start anew at once. The one
/// that comes second finds the catalogue of the first and starts nothing;
/// a start that died before its switch is taken away by the next pass,
/// never finished by it; and once one vault is started, the other device
/// has its key and joins it.
#[tokio::test]
async fn two_starters_end_with_one_vault() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (s1, s2) = (w.stuck().await, w.stuck().await);
    let manifest = s1.offered().await;
    assert_eq!(s2.offered().await, manifest);
    let old_root = w.fake.objects().remove(MANIFEST_KEY).unwrap();
    // The first dies right after it made its catalogue.
    {
        let _dies = Hooked::at(|step| step == 2);
        let died = s1.start(&manifest, true, None).await.expect_err("it died");
        assert!(died.message.contains("halted"), "{died}");
    }
    let c1 = s1.course().await.expect("a course cut off");
    assert_eq!(c1.stage, stage::MADE);
    assert!(!w.in_catalogue(&c1.catalogue).is_empty());
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), old_root, "the root was not switched");
    // The second finds it: nothing is started beside it.
    w.fake.age_objects(2 * DAY);
    w.refused(&s2, &manifest, recreate::words::ELSEWHERE).await;
    // The pass of the first takes its start away; it does not switch.
    s1.pass().await;
    assert!(s1.course().await.is_none() && s1.bound().await.is_none());
    assert!(w.in_catalogue(&c1.catalogue).is_empty());
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), old_root);
    assert!(s1.boxed.get(KEY_NEW).await.unwrap().is_none());
    // Now the second starts, and the first has the key of what it made.
    s2.start(&manifest, true, None).await.expect("the start of the second");
    let c2 = s2.course().await.unwrap();
    assert_eq!(w.root_names(), c2.catalogue);
    let status = w.refused(&s1, &manifest, words::CHANGED).await;
    assert_eq!(status.anew.as_ref().map(|a| a.offered), Some(false), "{status:?}");
    let shown = status.anew.unwrap().manifest.unwrap();
    w.refused(&s1, &shown, words::VAULT_OPENS).await;
    s1.join().await.expect("the vault of the second opens with the secret");
    assert_eq!(s1.bound().await.as_deref(), Some(c2.to_id.as_str()));
    assert_eq!(w.fake.objects().keys().filter(|key| key.ends_with(MANIFEST_KEY)).count(), 2, "one vault and its pointer");
}

/// The root is written by another device between the look and the switch
/// of a start, or right after its own write: the start gives up — its
/// catalogue goes, the root is what the other device put there, and
/// nothing of the old vault was touched.
#[tokio::test]
async fn a_root_written_under_a_start_ends_it_with_nothing_lost() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    let before = w.old_objects();
    let other = foreign_manifest(&Manifest::new_vault_id()).await;
    let old_root = w.fake.objects().remove(MANIFEST_KEY).unwrap();
    for step in [2u8, 3] {
        // Another device writes the root at this very moment: before the
        // switch of the start (2), or right after its write (3).
        let (fake, theirs) = (w.fake.clone(), other.clone());
        let races = Hooked::at(move |at| {
            if at == step {
                fake.put_object(MANIFEST_KEY, &theirs);
            }
            false
        });
        let refusal = s.start(&manifest, true, None).await.expect_err("the root is another device's");
        drop(races);
        assert_eq!(refusal.code, recreate::words::ELSEWHERE, "step {step}: {refusal}");
        assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), other, "step {step}: the root of the other device stays");
        assert!(w.fake.objects().keys().all(|key| !key.starts_with("v2-")), "step {step}: the catalogue of the start is gone");
        assert_eq!(w.old_objects(), before, "step {step}");
        assert!(s.course().await.is_none() && s.bound().await.is_none(), "step {step}");
        assert!(s.boxed.get(KEY_NEW).await.unwrap().is_none(), "step {step}");
        // The root of the account as it was, for the next round.
        w.fake.put_object(MANIFEST_KEY, &old_root);
        w.fake.age_objects(2 * DAY);
    }
    // A device that has the key began to make the vault anew between the
    // look and the switch: its catalogue came, the start goes.
    let theirs = format!("{}/{MANIFEST_KEY}", catalogue_of(&Manifest::new_vault_id()));
    let (fake, key, bytes) = (w.fake.clone(), theirs.clone(), other.clone());
    let races = Hooked::at(move |at| {
        if at == 2 {
            fake.put_object(&key, &bytes);
        }
        false
    });
    let refusal = s.start(&manifest, true, None).await.expect_err("a re-creation began");
    drop(races);
    assert_eq!(refusal.code, recreate::words::ELSEWHERE, "{refusal}");
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), old_root, "the root was never written");
    let catalogues: Vec<String> = w.fake.objects().into_keys().filter(|key| key.starts_with("v2-")).collect();
    assert_eq!(catalogues, [theirs], "the catalogue of the other device alone is left");
    assert_eq!(w.old_objects(), before);
    assert!(s.course().await.is_none() && s.bound().await.is_none());
}

/// The old vault lives in a catalogue, and a device that has its key
/// wraps its manifest again between the look and the switch of a start
/// (it was confirmed: the vault opens with the secret of the account
/// now). The root is the same, the vault is not the one the facts were
/// read of: the start goes, and the vault is joined.
#[tokio::test]
async fn a_manifest_wrapped_again_under_a_start_ends_it() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (_, old_root) = w.made_anew().await;
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    let refused = s.join().await.expect_err("no key of this device opens the vault");
    assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
    let manifest = s.offered().await;
    let (pointer, key) = (w.fake.objects().remove(MANIFEST_KEY).unwrap(), format!("{}/{MANIFEST_KEY}", catalogue_of(&old_root)));
    let wrapped = foreign_manifest(&w.a.bound().await.unwrap()).await;
    let (fake, at_key, bytes) = (w.fake.clone(), key.clone(), wrapped.clone());
    let races = Hooked::at(move |at| {
        if at == 2 {
            fake.put_object(&at_key, &bytes);
        }
        false
    });
    let refusal = s.start(&manifest, true, None).await.expect_err("the vault is not the one that was read");
    drop(races);
    assert_eq!(refusal.code, recreate::words::ELSEWHERE, "{refusal}");
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), pointer, "the root was never written");
    assert_eq!(w.fake.objects().remove(&key).unwrap(), wrapped, "the manifest of the other device stays");
    let catalogues: std::collections::BTreeSet<String> =
        w.fake.objects().into_keys().filter_map(|key| key.split('/').next().map(str::to_string)).filter(|top| top.starts_with("v2-")).collect();
    assert_eq!(catalogues.into_iter().collect::<Vec<_>>(), [catalogue_of(&old_root)], "the catalogue of the start is gone");
    assert!(s.course().await.is_none() && s.bound().await.is_none());
}

/// A device bound to the old vault comes late. It is not moved and writes
/// nothing: it is told `vault_started_anew`, and keeps what it holds.
/// Once it leaves its vault and joins the new one, what it holds — also
/// what was only in the old vault and on it — is in the new vault.
#[tokio::test]
async fn a_device_bound_to_the_old_vault_stays_and_is_told() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let b = Dev::new(&w.fake, Stand::Secret(1, K1)).await;
    b.join().await.expect("a second device of the account");
    b.sync().await;
    assert_eq!(b.things().await.len(), 4);
    w.fake.age_objects(2 * DAY);
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    s.sync().await;

    // It comes back with an edit it never sent, and is to be confirmed.
    b.run("INSERT INTO things (id, name) VALUES ('t-late', 'made while away')").await;
    b.pq.set(Stand::Unconfirmed(2), Some(Stand::Unconfirmed(2)));
    let storage = w.fake.objects();
    let refused = b.cycle().await.expect_err("it does not hold the secret of the account");
    assert!(refused.to_string().contains(vault::words::NEEDS_CONFIRM), "{refused}");
    // It cannot read what the root points to, but it has the key of its
    // vault and says there that it is here: one object among its own, and
    // nothing else. Its status says nothing of a start yet.
    let mark = b.mark().await;
    let mut marked = storage.clone();
    marked.insert(mark.clone(), w.fake.objects().remove(&mark).expect("the mark of a device to be confirmed"));
    let storage = marked;
    assert_eq!(w.fake.objects(), storage, "it wrote its mark and nothing else");
    let status = b.status().await;
    assert!(status.anew.is_none() && status.why_not.as_deref() != Some("started_anew"), "{status:?}");
    assert_eq!(w.fake.objects(), storage, "its look wrote nothing");
    // Confirmed: it reads the origin of the new vault, and stays.
    b.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let refused = b.cycle().await.expect_err("the vault of this device was replaced, not moved");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    assert_eq!(w.fake.objects(), storage, "the mark is the one it wrote before");
    let refused = b.cycle().await.expect_err("as before");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    assert_eq!(w.fake.objects(), storage, "the mark is written once");
    assert_eq!(b.bound().await.as_deref(), Some(w.old.as_str()), "it is bound as before");
    assert_eq!(b.things().await.len(), 5, "it holds what it held");
    let status = b.status().await;
    assert_eq!((status.opens, status.why_not.as_deref()), (false, Some("started_anew")), "{status:?}");
    let anew = status.anew.clone().expect("the start made elsewhere");
    assert_eq!((anew.stage.as_str(), anew.at, anew.can_undo), (stage::ELSEWHERE, c.started_at, false), "{status:?}");
    // Until when the start is taken back on the device that made it.
    assert_eq!(anew.delete_at, c.started_at + recreate::KEEP_OLD.as_secs(), "{status:?}");
    assert_eq!(w.fake.objects(), storage, "the look wrote nothing either");
    // It cannot take the start back, nor start one.
    assert_eq!(b.undo(Some(true)).await.expect_err("not the device of the start").code, words::NONE);
    assert_eq!(b.start(&"00".repeat(32), true, Some(true)).await.expect_err("bound").code, words::VAULT_OPENS);
    assert_eq!(w.fake.objects(), storage);

    // The seven days pass. A device with the key of the old vault said it
    // is there: nothing of that vault goes, and the device of the start
    // says why it waits.
    let old = w.old_objects();
    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(w.old_objects(), old, "the old vault is whole while a device with its key is there");
    let waits = s.course().await.expect("the course waits");
    assert_eq!((waits.stage.as_str(), waits.paused.as_str()), (stage::SWITCHED, paused::OLD_IN_USE));
    let status = s.status().await;
    assert_eq!(status.anew.as_ref().and_then(|a| a.paused.as_deref()), Some(paused::OLD_IN_USE), "{status:?}");
    assert!(status.anew.is_some_and(|a| a.can_undo), "the start is still taken back");

    // The person moves the late device: it leaves and joins, and what it
    // holds is published — the things of the old vault among them. Its
    // mark goes from the old vault.
    b.leave().await;
    b.join().await.expect("the new vault opens with the secret");
    assert_eq!(b.bound().await.as_deref(), Some(c.to_id.as_str()));
    b.sync().await;
    s.sync().await;
    assert_eq!(s.things().await, ["t-1", "t-2", "t-3", "t-4", "t-late"]);
    let status = b.status().await;
    assert!(status.opens && status.anew.is_none(), "{status:?}");
    assert!(!w.fake.objects().contains_key(&mark), "the device moved: its mark is gone");
    assert!(settings::get(&b.db, MET_KEY).await.is_none());
    // Nothing holds the old vault any more: it goes.
    s.pass().await;
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert!(s.course().await.is_none());
}

/// A device bound to the old vault met the start, and the start is taken
/// back: the root names the vault of that device again, it syncs as
/// before, and what it said in its vault goes.
#[tokio::test]
async fn a_start_taken_back_takes_the_mark_of_a_late_device_away() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    w.fake.age_objects(2 * DAY);
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let refused = w.a.cycle().await.expect_err("replaced");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    let mark = w.a.mark().await;
    assert!(w.fake.objects().contains_key(&mark));
    assert_eq!(w.a.status().await.why_not.as_deref(), Some("started_anew"));

    s.undo(None).await.expect("nothing was written into the new vault by another device");
    assert_eq!(w.root_names(), w.old);
    let status = w.a.status().await;
    assert!(status.anew.is_none(), "{status:?}");
    assert!(!w.fake.objects().contains_key(&mark), "the mark is gone with the start");
    assert!(settings::get(&w.a.db, MET_KEY).await.is_none());
    w.a.sync().await;
}

/// A device bound to the old vault met the start and left its vault: it
/// has no key of it any more, its mark goes, and the old vault goes on
/// its day.
#[tokio::test]
async fn a_late_device_that_left_the_old_vault_holds_it_no_longer() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.a.cycle().await.expect_err("replaced");
    let mark = w.a.mark().await;
    assert!(w.fake.objects().contains_key(&mark));
    w.a.leave().await;
    let status = w.a.status().await;
    assert!(status.anew.as_ref().is_none_or(|a| a.stage != stage::ELSEWHERE), "{status:?}");
    assert!(!w.fake.objects().contains_key(&mark), "it left: its mark is gone");
    let _clock = w.week_later();
    s.pass().await;
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert!(s.course().await.is_none());
}

/// The old vault lives in a catalogue, and a device bound to it met the
/// start: its mark lies among its own objects in that catalogue. The vault
/// started anew is then made anew in its turn (14.3), and the person moves
/// the late device: it joins the vault the root names now — one made from
/// the vault it met, not that vault. It is bound to another vault than the
/// one that was replaced: its mark goes, and the old vault goes on its day.
#[tokio::test]
async fn a_late_device_moved_to_a_vault_made_from_the_new_one_takes_its_mark_away() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (_, old_root) = w.made_anew().await;
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    s.join().await.expect_err("no key of this device opens the vault");
    s.start(&s.offered().await, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    s.sync().await;
    let before = w.in_catalogue(&old_root);

    // The device bound to the old vault comes back and says it is there.
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let refused = w.a.cycle().await.expect_err("replaced");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    let mark = format!("{}/{}", catalogue_of(&old_root), w.a.mark().await);
    let mut marked = before.clone();
    marked.insert(mark.clone(), w.fake.objects().remove(&mark).expect("the mark, in the catalogue of the old vault"));
    assert_eq!(w.in_catalogue(&old_root), marked, "one object more, and nothing else");

    // The starter makes its vault anew (a build of before: this one
    // refuses while the old vault waits).
    s.recreate_as_before().await;
    let made = s.bound().await.unwrap();
    assert_ne!(made, c.to_id);
    assert_eq!(w.in_catalogue(&old_root), marked, "the old vault waits");
    // The root names neither the vault started anew nor the old one: the
    // start is not taken back, and the status does not offer it.
    let storage = w.fake.objects();
    let status = s.status().await;
    assert!(status.anew.as_ref().is_some_and(|a| a.stage == stage::SWITCHED && !a.can_undo), "{status:?}");
    assert_eq!(s.undo(Some(true)).await.expect_err("made anew since").code, words::SUPERSEDED);
    assert_eq!(w.fake.objects(), storage);

    // The person moves the late device: the root names the vault made
    // from the one it met.
    w.a.leave().await;
    w.a.join().await.expect("the vault the root names opens with the secret");
    assert_eq!(w.a.bound().await.as_deref(), Some(made.as_str()));
    let status = w.a.status().await;
    assert!(status.anew.is_none(), "{status:?}");
    assert!(!w.fake.objects().contains_key(&mark), "bound to another vault: its mark is gone");
    assert!(settings::get(&w.a.db, MET_KEY).await.is_none());

    // Nothing holds the old vault: it goes on its day.
    let _clock = w.week_later();
    s.pass().await;
    assert!(w.in_catalogue(&old_root).is_empty(), "{:?}", w.in_catalogue(&old_root).keys());
    assert!(s.course().await.is_none());
}

/// The usual late device: the secret of the account was reset on the
/// device that made the start, and this one comes back to be confirmed.
/// It cannot open the vault the root points to — but it has the key of
/// its own, and its mark keeps that vault on its day, confirmed or not.
/// The start taken back, the mark goes at its next look.
#[tokio::test]
async fn a_late_device_to_be_confirmed_keeps_the_old_vault() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    w.a.pq.set(Stand::Unconfirmed(2), Some(Stand::Unconfirmed(2)));
    let refused = w.a.cycle().await.expect_err("it does not hold the secret of the account");
    assert!(refused.to_string().contains(vault::words::NEEDS_CONFIRM), "{refused}");
    let mark = w.a.mark().await;
    assert!(w.fake.objects().contains_key(&mark), "a device to be confirmed says it is there");
    let before = w.old_objects();

    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(w.old_objects(), before, "nobody confirmed it within seven days: its vault is whole");
    assert_eq!(s.course().await.map(|c| c.paused), Some(paused::OLD_IN_USE.to_string()));

    s.undo(None).await.expect("the start is taken back");
    assert_eq!(w.root_names(), w.old);
    w.a.status().await;
    assert!(!w.fake.objects().contains_key(&mark), "the root names its vault again: the mark is gone");
    assert!(settings::get(&w.a.db, MET_KEY).await.is_none());
}

/// The same device under a re-creation (14.3), where the vault the root
/// points to was made from its own: its mark is one object more among
/// those step 9 removes, nothing of the re-creation waits for it, and
/// confirmed it moves as any device.
#[tokio::test]
async fn the_mark_of_a_device_to_be_confirmed_is_not_in_the_way_of_a_re_creation() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let b = Dev::new(&w.fake, Stand::Secret(1, K1)).await;
    b.join().await.expect("a second device of the account");
    b.sync().await;
    w.a.recreate_start().await.expect("the re-creation");
    let made = w.root_names();
    assert_ne!(made, w.old);
    b.pq.set(Stand::Unconfirmed(1), Some(Stand::Unconfirmed(1)));
    let refused = b.cycle().await.expect_err("it does not hold the secret of the account");
    assert!(refused.to_string().contains(vault::words::NEEDS_CONFIRM), "{refused}");
    let mark = b.mark().await;
    assert!(w.fake.objects().contains_key(&mark));

    w.a.recreate_end().await;
    assert!(w.old_objects().is_empty(), "step 9 removed the old vault, the mark with it: {:?}", w.old_objects().keys());
    b.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    b.sync().await;
    assert_eq!(config::load_root(&b.db).await, made, "confirmed, it moved");
    let status = b.status().await;
    assert!(status.opens && status.anew.is_none(), "{status:?}");
    assert!(settings::get(&b.db, MET_KEY).await.is_none());
    assert!(!w.fake.objects().keys().any(|key| key.ends_with(&format!("/{MARK}"))));
}

/// The vault started anew is made anew in its turn inside the seven days
/// (by a build of before), and the late device, still bound to the old
/// vault, opens its status before any cycle. It is bound to the vault that
/// was replaced and has its key: the look takes no mark away and writes
/// nothing into that vault, the old vault stays on its day, and the next
/// cycle reads which vault the root names now.
async fn a_look_keeps_the_mark(in_catalogue: bool) {
    let w = World::new(Stand::Secret(1, K1)).await;
    let old_root = if in_catalogue { w.made_anew().await.1 } else { String::new() };
    let old = || if in_catalogue { w.in_catalogue(&old_root) } else { w.old_objects() };
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    s.join().await.expect_err("no key of this device opens the vault");
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let refused = w.a.cycle().await.expect_err("replaced");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    let mark = match in_catalogue {
        true => format!("{}/{}", catalogue_of(&old_root), w.a.mark().await),
        false => w.a.mark().await,
    };
    assert!(w.fake.objects().contains_key(&mark));
    s.recreate_as_before().await;
    let made = s.bound().await.unwrap();
    let before = old();
    assert!(before.contains_key(&mark));

    // The look, before any cycle.
    let status = w.a.status().await;
    let now = old();
    let differ: Vec<&String> =
        before.keys().chain(now.keys()).filter(|key| before.get(*key) != now.get(*key)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    assert!(differ.is_empty(), "the look wrote nothing into the old vault, and the mark is there; changed: {differ:?}");
    assert_eq!(status.why_not.as_deref(), Some("started_anew"), "{status:?}");
    assert!(settings::get(&w.a.db, MET_KEY).await.is_some());
    // The app is closed before a cycle; the day comes.
    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(old(), before, "a device with its key is there: the old vault is whole");
    assert_eq!(s.course().await.map(|c| c.paused), Some(paused::OLD_IN_USE.to_string()));
    // The cycle reads what the root names now.
    let refused = w.a.cycle().await.expect_err("replaced");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    let met: Met = settings::get_json(&w.a.db, MET_KEY).await.expect("the note");
    assert_eq!((met.to.as_str(), met.mark.as_deref()), (made.as_str(), Some(mark.as_str())));
    assert_eq!(old(), before);
}

#[tokio::test]
async fn a_look_keeps_the_mark_of_a_device_still_bound_to_an_old_vault_at_the_root() {
    let _turn = TURN.lock().await;
    a_look_keeps_the_mark(false).await;
}

#[tokio::test]
async fn a_look_keeps_the_mark_of_a_device_still_bound_to_an_old_vault_in_a_catalogue() {
    let _turn = TURN.lock().await;
    a_look_keeps_the_mark(true).await;
}

/// A vault started anew is not made anew (14.3) while the vault it
/// replaced waits for its day: the re-creation would close the way back
/// to that vault for good. Refused on the device that made the start and
/// on any device of the new vault, with nothing written; once the old
/// vault has gone it is made anew as any vault.
#[tokio::test]
async fn a_vault_started_anew_is_not_made_anew_while_the_old_one_waits() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    let d = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    d.join().await.expect("a holder joins the new vault");
    d.sync().await;
    let storage = w.fake.objects();
    for dev in [&s, &d] {
        let refusal = dev.recreate_start().await.expect_err("the old vault waits");
        assert!(refusal.to_string().contains(recreate::words::ANEW_PENDING), "{refusal}");
        assert!(!recreate::running(&dev.db).await.unwrap(), "no course of a re-creation stands");
    }
    assert_eq!(w.fake.objects(), storage, "a refused re-creation writes nothing");
    let status = s.status().await;
    assert!(status.anew.is_some_and(|a| a.can_undo), "the start is still taken back");

    let clock = w.week_later();
    s.pass().await;
    assert!(w.old_objects().is_empty() && s.course().await.is_none());
    // (The clocks agree again: the requests of an escrow do not follow a
    // clock of the server that differs.)
    drop(clock);
    w.fake.skew_clock(0);
    let made = w.root_names();
    s.recreate().await;
    assert_ne!(w.root_names(), made, "the old vault has gone: the vault is made anew");
}

/// Nor does the status offer the re-creation the start would refuse: a
/// vault started anew that is to be made anew (the secret changed) has no
/// remedy `recreate` while the old vault lies there inside its seven
/// days, and has it once the day has come — the old vault still there —
/// or once the old vault has gone.
#[tokio::test]
async fn no_re_creation_is_offered_while_the_old_vault_waits() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    // The secret of the account is reset: the holder wraps the vault
    // again, and it is to be made anew.
    const K3: [u8; 32] = [0x53; 32];
    s.pq.set(Stand::Secret(3, K3), Some(Stand::Secret(3, K3)));
    s.pq.leak(Some(3));
    let status = s.status().await;
    assert!(status.warning.is_some(), "{status:?}");
    assert_eq!(status.remedy, None, "{status:?}");
    // The day has come by the clock of this device, and nothing removed
    // the old vault (no pass ran): the re-creation is offered again.
    {
        let _clock = DeviceClock::ahead(WEEK as i64);
        let status = s.status().await;
        assert_eq!(status.remedy.as_deref(), Some(vault::remedy::RECREATE), "{status:?}");
        assert!(!w.old_objects().is_empty(), "the old vault lies there still");
    }
    assert_eq!(s.status().await.remedy, None, "inside the seven days again");
    // The old vault goes on its day; a device whose clock still stands
    // inside the seven days goes by what lies in the storage.
    {
        let _clock = w.week_later();
        s.pass().await;
        assert!(w.old_objects().is_empty());
    }
    w.fake.skew_clock(0);
    // Minutes later the look lists again, and never after.
    let mut seen: OldSeen = settings::get_json(&s.db, OLD_KEY).await.expect("what the look found");
    assert!(seen.lies);
    seen.at -= LISTED_FOR + 1;
    settings::set_json(&s.db, OLD_KEY, &seen).await.unwrap();
    let status = s.status().await;
    assert_eq!(status.remedy.as_deref(), Some(vault::remedy::RECREATE), "{status:?}");
    assert_eq!(settings::get_json::<OldSeen>(&s.db, OLD_KEY).await.map(|seen| seen.lies), Some(false));
}

/// The device that made the start is gone (lost, wiped), and only it
/// removes the old vault: that vault lies in the storage for good. The
/// refusal ends on the day of the old vault by the clock of the server
/// all the same: inside the seven days a device of the new vault is
/// refused, after them it makes the vault anew over the old one that
/// still lies there, and nothing of the old one is touched. `ahead`: the
/// clock of the device that made the start ran that far ahead (behind
/// when negative), and its origin dates the start so — the seven days are
/// counted from when the storage says the root was written.
async fn made_anew_after_the_day(ahead: i64) {
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    {
        let _clock = DeviceClock::ahead(ahead);
        s.start(&manifest, true, None).await.expect("the start");
    }
    s.sync().await;
    let d = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    d.join().await.expect("a holder joins the new vault");
    d.sync().await;
    // The device that made the start never runs again.
    drop(s);
    let before = w.old_objects();
    assert!(!before.is_empty());
    let made = w.root_names();

    // Six days on, by the clock of the server.
    w.fake.skew_clock((6 * DAY) as i64);
    let refusal = d.recreate_start().await.expect_err("the old vault waits");
    assert!(refusal.to_string().contains(recreate::words::ANEW_PENDING), "{refusal}");
    assert!(!recreate::running(&d.db).await.unwrap());
    // Its day.
    w.fake.skew_clock(WEEK as i64);
    d.recreate_start().await.expect("the day of the old vault has come: the vault is made anew");
    assert!(recreate::running(&d.db).await.unwrap(), "the course of the re-creation stands");
    // (The clocks agree again: the requests of an escrow do not follow a
    // clock of the server that differs.)
    w.fake.skew_clock(0);
    d.recreate_end().await;
    assert_ne!(w.root_names(), made, "the root points to the vault made from the one started anew");
    assert_eq!(w.old_objects(), before, "nothing of the old vault was touched");
}

#[tokio::test]
async fn a_vault_started_anew_is_made_anew_after_the_day_with_the_old_one_still_there() {
    let _turn = TURN.lock().await;
    made_anew_after_the_day(0).await;
}

/// A late device with the key of the old vault left its mark there and
/// never came again: the course waits with `old_in_use` for good. The
/// status tells the way out — the word of the person — with what stands in
/// the old vault and what may be lost with it; the word without `confirm`
/// does nothing; with it the old vault goes, as on its day.
#[tokio::test]
async fn the_old_vault_goes_on_the_word_of_the_person_though_a_device_left_its_mark() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    let made = w.root_names();
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let refused = w.a.cycle().await.expect_err("replaced");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    assert!(w.fake.objects().contains_key(&w.a.mark().await));
    assert!(s.status().await.anew.is_some_and(|a| a.way_out.is_none()), "nothing waits yet");
    let before = w.old_objects();

    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(s.course().await.map(|c| c.paused), Some(paused::OLD_IN_USE.to_string()));
    let anew = s.status().await.anew.expect("the course");
    let way = anew.way_out.clone().unwrap_or_else(|| panic!("the way out of the pause: {anew:?}"));
    assert_eq!(way.word, WORD_DELETE_OLD);
    assert_eq!(way.may_lose, [may_lose::ROWS_NOT_PULLED, may_lose::FILES_NOT_DOWNLOADED]);
    assert!(!way.written_after && way.read_at > 0, "{way:?}");
    let late = config::device_id(&w.a.db).await.unwrap();
    assert_eq!(way.marks.len(), 1, "{way:?}");
    assert_eq!((way.marks[0].device.as_str(), way.marks[0].name.as_deref()), (late.as_str(), None));
    assert!(way.marks[0].at > 0, "when the device said it is there: {way:?}");

    for confirm in [None, Some(false)] {
        let refusal = s.delete_old(confirm).await.expect_err("not without the word of the person");
        assert_eq!(refusal.code, words::DELETE_UNCONFIRMED, "{refusal}");
        assert_eq!(w.old_objects(), before);
        assert_eq!(s.course().await.map(|c| c.stage), Some(stage::SWITCHED.to_string()));
    }
    let status = s.delete_old(Some(true)).await.expect("the old vault goes on the word of the person");
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert!(s.course().await.is_none() && status.anew.is_none(), "{status:?}");
    assert_eq!(w.root_names(), made, "the root and the new vault are as they were");
    assert!(status.opens, "{status:?}");
}

/// The word is for what the person was shown. The screen showed one
/// device; a second one left its mark, and a pass read it — the word that
/// names the reading shown is refused, the old vault is whole, and the
/// status tells of both. A third device leaves its mark and no pass has
/// read it: the word that names the last reading is refused all the same,
/// for the old vault is read once more under the word. With what stands
/// there shown, the old vault goes.
#[tokio::test]
async fn the_word_is_refused_over_a_mark_the_person_was_not_shown() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.a.cycle().await.expect_err("replaced");
    let _clock = w.week_later();
    s.pass().await;
    let way_out = |s: &Dev| {
        let handle = s.handle();
        async move { vault::cloud_vault_status(handle).await.unwrap().anew.and_then(|a| a.way_out).expect("the way out") }
    };
    let first = way_out(&s).await;
    assert_eq!(first.marks.len(), 1, "{first:?}");
    let before = w.old_objects();
    assert_eq!(s.delete_old_shown(Some(true), None).await.expect_err("no reading named").code, words::DELETE_STALE);

    // A second device says it is there, and a pass reads it.
    let second = Manifest::new_vault_id();
    w.fake.put_object(&format!("devices/{second}/{MARK}"), br#"{"at":7,"to":"the new vault"}"#);
    s.pass().await;
    let refusal = s.delete_old_shown(Some(true), Some(first.read_at)).await.expect_err("the person saw one device");
    assert_eq!(refusal.code, words::DELETE_STALE, "{refusal}");
    let seen = way_out(&s).await;
    assert!(seen.read_at > first.read_at, "a reading of its own: {} after {}", seen.read_at, first.read_at);
    assert!(seen.marks.iter().any(|mark| mark.device == second && mark.at == 7), "{seen:?}");
    assert_eq!(seen.marks.len(), 2);

    // A third one, which no pass has read.
    let third = Manifest::new_vault_id();
    w.fake.put_object(&format!("devices/{third}/{MARK}"), br#"{"at":9,"to":"the new vault"}"#);
    let before: BTreeMap<String, Vec<u8>> = before.into_iter().chain(w.old_objects()).collect();
    let refusal = s.delete_old_shown(Some(true), Some(seen.read_at)).await.expect_err("the person saw two devices");
    assert_eq!(refusal.code, words::DELETE_STALE, "{refusal}");
    assert_eq!(w.old_objects(), before, "nothing of the old vault went");
    assert_eq!(s.course().await.map(|c| (c.stage, c.paused)), Some((stage::SWITCHED.to_string(), paused::OLD_IN_USE.to_string())));
    let last = way_out(&s).await;
    assert!(last.read_at > seen.read_at && last.marks.len() == 3, "{last:?}");

    // One of them is moved and takes its mark away: no news to the person.
    w.fake.remove_object(&format!("devices/{second}/{MARK}"));
    s.delete_old_shown(Some(true), Some(last.read_at)).await.expect("all that stands there was shown");
    assert!(w.old_objects().is_empty() && s.course().await.is_none());
}

/// The word deletes nothing before the day of the old vault. With no
/// pause there is nothing it is for; and a course that waits by a pass
/// made under a clock of the server that ran ahead is held to the seven
/// days of the server as it tells them now. Nor on an account that takes
/// no writes.
#[tokio::test]
async fn the_word_deletes_nothing_before_the_day_of_the_old_vault() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.a.cycle().await.expect_err("replaced");
    let before = w.old_objects();
    let held = |s: &Dev| {
        let db = s.db.clone();
        async move { load(&db).await.ok().flatten().map(|c| (c.stage, c.paused)) }
    };

    let refusal = s.delete_old(Some(true)).await.expect_err("the course does not wait");
    assert_eq!(refusal.code, words::DELETE_NOT_WAITING, "{refusal}");
    assert_eq!(w.old_objects(), before);
    {
        let _clock = w.week_later();
        s.pass().await;
        assert_eq!(held(&s).await, Some((stage::SWITCHED.to_string(), paused::OLD_IN_USE.to_string())));
        // The account takes no writes on that day.
        w.fake.set_usage_state(Some("grace"));
        let refusal = s.delete_old(Some(true)).await.expect_err("an account in its grace");
        assert_eq!(refusal.code, recreate::words::READ_ONLY, "{refusal}");
        w.fake.set_usage_state(None);
        assert_eq!(w.old_objects(), before);
    }
    // The clock of the server is right again: no seven days have passed.
    w.fake.skew_clock(0);
    let refusal = s.delete_old(Some(true)).await.expect_err("seven days have not passed on the server");
    assert_eq!(refusal.code, words::DELETE_EARLY, "{refusal}");
    assert_eq!(w.old_objects(), before, "nothing of the old vault went");
    assert_eq!(held(&s).await, Some((stage::SWITCHED.to_string(), paused::OLD_IN_USE.to_string())));
}

/// Nor while a re-creation of the new vault runs on this device: its
/// steps and the deletion of the old vault are not made side by side.
#[tokio::test]
async fn the_word_is_refused_under_a_re_creation_that_runs_here() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.a.cycle().await.expect_err("replaced");
    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(s.course().await.map(|c| c.paused), Some(paused::OLD_IN_USE.to_string()));
    // The day of the old vault has come: the new one is made anew.
    s.recreate_start().await.expect("the re-creation");
    assert!(recreate::running(&s.db).await.unwrap());
    let before = w.old_objects();

    let refusal = s.delete_old(Some(true)).await.expect_err("a re-creation runs here");
    assert_eq!(refusal.code, recreate::words::RUNNING, "{refusal}");
    assert_eq!(w.old_objects(), before);
    assert_eq!(s.course().await.map(|c| c.stage), Some(stage::SWITCHED.to_string()));
}

/// Nor over a root that names neither the vault started anew nor one made
/// from it — a vault this device knows nothing of, or the old vault again:
/// nothing of the old vault goes, and the course stays as it stood.
#[tokio::test]
async fn the_word_is_refused_over_a_root_that_names_another_vault() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let old_root = w.fake.objects().remove(MANIFEST_KEY).unwrap();
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    w.a.cycle().await.expect_err("replaced");
    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(s.course().await.map(|c| c.paused), Some(paused::OLD_IN_USE.to_string()));
    let before = w.old_objects();

    let other = Manifest::new_vault_id();
    let third = foreign_manifest(&other).await;
    w.fake.put_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)), &foreign_manifest(&Manifest::new_vault_id()).await);
    for (root, what) in [(&third, "a third vault"), (&old_root, "the old vault again")] {
        w.fake.put_object(MANIFEST_KEY, root);
        let refusal = s.delete_old(Some(true)).await.expect_err(what);
        assert_eq!(refusal.code, words::DELETE_ROOT, "{what}: {refusal}");
        assert_eq!(w.old_objects(), before, "{what}");
        let c = s.course().await.expect("the course stands");
        assert_eq!((c.stage.as_str(), c.paused.as_str()), (stage::SWITCHED, paused::OLD_IN_USE), "{what}");
    }
}

/// What keeps the old vault is a write after the switch, and the new
/// vault was made anew meanwhile: the status tells of the write and of no
/// device, and on the word the old vault goes under a root that names a
/// vault made from the one started anew.
#[tokio::test]
async fn the_word_takes_an_old_vault_written_after_the_switch_under_a_vault_made_from_the_new_one() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.fake.put_object("devices/0123456789abcdef0123456789abcdef/log/000000000042", b"a sealed entry of the log of a device that was writing");
    s.recreate_as_before().await;
    let made = w.root_names();
    let before = w.old_objects();

    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(w.old_objects(), before);
    let way = s.status().await.anew.and_then(|a| a.way_out).expect("the way out");
    assert!(way.written_after && way.marks.is_empty(), "{way:?}");
    s.delete_old(Some(true)).await.expect("the old vault goes on the word of the person");
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert!(s.course().await.is_none());
    assert_eq!(w.root_names(), made);
}

#[tokio::test]
async fn the_day_of_the_old_vault_is_not_put_off_by_a_clock_that_ran_ahead() {
    let _turn = TURN.lock().await;
    made_anew_after_the_day((30 * DAY) as i64).await;
}

/// Nor brought nearer by one that ran behind: the way back is not closed
/// before the seven days of the server.
#[tokio::test]
async fn the_day_of_the_old_vault_is_not_brought_nearer_by_a_clock_that_ran_behind() {
    let _turn = TURN.lock().await;
    made_anew_after_the_day(-((8 * DAY) as i64)).await;
}

/// A vault made from the one started anew names the vault replaced too,
/// and its root was written a moment ago. The way back was closed when it
/// was made: it is made anew again as any vault, inside the seven days
/// and with the old vault still there.
#[tokio::test]
async fn a_vault_made_from_the_one_started_anew_waits_for_no_day() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    s.recreate_as_before().await;
    let (made, before) = (w.root_names(), w.old_objects());
    assert!(!before.is_empty());
    s.recreate().await;
    assert_ne!(w.root_names(), made);
    assert_eq!(w.old_objects(), before, "nothing of the old vault was touched");
}

/// A late device wrote its mark while the old vault was being removed,
/// after the listing the removal went by: the mark lies alone where the
/// vault was, and nothing will ever take it away. It is no vault: the
/// vault started anew is made anew inside the seven days as after any
/// old vault that has gone, and the mark is taken away.
#[tokio::test]
async fn a_mark_left_alone_where_the_old_vault_was_keeps_nothing_waiting() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    {
        let _clock = w.week_later();
        s.pass().await;
        assert!(w.old_objects().is_empty() && s.course().await.is_none());
    }
    // Inside the seven days by the clock of the server, as a removal that
    // nothing bounds would be.
    w.fake.skew_clock(0);
    let mark = format!("devices/{}/{MARK}", Manifest::new_vault_id());
    w.fake.put_object(&mark, br#"{"at":1,"to":"a vault"}"#);

    let made = w.root_names();
    s.recreate_start().await.expect("a mark alone is no vault that waits");
    assert!(!w.fake.objects().contains_key(&mark), "the mark that outlived its vault is taken away");
    s.recreate_end().await;
    assert_ne!(w.root_names(), made);
}

/// The card of a device (`card.bin`, platform-spec 9.8) written into the
/// old vault after the switch is no write that keeps it: the old vault
/// goes on its day as if no card were there.
#[tokio::test]
async fn a_card_written_into_the_old_vault_after_the_switch_holds_nothing() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    w.fake.put_object("devices/0123456789abcdef0123456789abcdef/card.bin", b"a sealed card");

    let _clock = w.week_later();
    s.pass().await;
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert!(s.course().await.is_none());
}

/// A card left alone where the old vault was is no vault either: the
/// vault started anew is made anew inside the seven days, and the card is
/// taken away.
#[tokio::test]
async fn a_card_left_alone_where_the_old_vault_was_keeps_nothing_waiting() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    {
        let _clock = w.week_later();
        s.pass().await;
        assert!(w.old_objects().is_empty() && s.course().await.is_none());
    }
    w.fake.skew_clock(0);
    let card = format!("devices/{}/card.bin", Manifest::new_vault_id());
    w.fake.put_object(&card, b"a sealed card");

    let made = w.root_names();
    s.recreate_start().await.expect("a card alone is no vault that waits");
    assert!(!w.fake.objects().contains_key(&card), "the card that outlived its vault is taken away");
    s.recreate_end().await;
    assert_ne!(w.root_names(), made);
}

/// A device to be confirmed whose vault lies in a catalogue met a vault
/// it cannot open in the place of its own. Its look finds its own vault
/// whole in that catalogue; it writes nothing there all the same — a
/// write into a vault that waits for its day would keep it for good, the
/// mark of the device taken away or not — and says what a device at the
/// root says: the root points on.
#[tokio::test]
async fn a_look_of_a_device_to_be_confirmed_writes_nothing_into_an_old_vault_in_a_catalogue() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (_, old_root) = w.made_anew().await;
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    s.join().await.expect_err("no key of this device opens the vault");
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    // The secret was reset under the device, and it knows of the leak:
    // what its look would add to the origin of its vault.
    w.a.pq.set(Stand::Unconfirmed(2), Some(Stand::Unconfirmed(2)));
    w.a.pq.leak(Some(2));
    let refused = w.a.cycle().await.expect_err("it does not hold the secret of the account");
    assert!(refused.to_string().contains(vault::words::NEEDS_CONFIRM), "{refused}");
    let mark = format!("{}/{}", catalogue_of(&old_root), w.a.mark().await);
    assert!(w.fake.objects().contains_key(&mark), "a device to be confirmed says it is there");
    let met: Met = settings::get_json(&w.a.db, MET_KEY).await.expect("the note");
    assert!(met.closed);
    let before = w.in_catalogue(&old_root);

    let status = w.a.status().await;
    let now = w.in_catalogue(&old_root);
    let differ: Vec<&String> = before
        .keys()
        .chain(now.keys())
        .filter(|key| before.get(*key) != now.get(*key))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(differ.is_empty(), "the look wrote nothing into the old vault; changed: {differ:?}");
    assert_eq!((status.opens, status.why_not.as_deref()), (false, Some("moved")), "{status:?}");
    assert!(settings::get(&w.a.db, MET_KEY).await.is_some(), "and its mark stays");
    // Its day: the mark alone keeps the old vault, no write of a look.
    let _clock = w.week_later();
    s.pass().await;
    let c = s.course().await.expect("the course waits");
    assert_eq!(c.paused, paused::OLD_IN_USE);
    let held = c.held.expect("what the pass found");
    assert!(!held.written_after && held.marks.len() == 1, "by the mark, not by a write after the switch: {held:?}");
}

/// The first thing a late device does is a look of its status, before any
/// cycle: it has no note of what stands in the place of its vault yet. Its
/// vault lies whole in its catalogue; the root names another vault, and
/// the look writes nothing — what stands there is for the cycle to read.
#[tokio::test]
async fn a_look_before_the_first_cycle_writes_nothing_into_an_old_vault_in_a_catalogue() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (_, old_root) = w.made_anew().await;
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    s.join().await.expect_err("no key of this device opens the vault");
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    // What its look would add to the origin of its vault.
    w.a.pq.set(Stand::Unconfirmed(2), Some(Stand::Unconfirmed(2)));
    w.a.pq.leak(Some(2));
    let before = w.in_catalogue(&old_root);

    let status = w.a.status().await;
    assert!(settings::get(&w.a.db, MET_KEY).await.is_none(), "no cycle ran: the device has no note");
    let now = w.in_catalogue(&old_root);
    let differ: Vec<&String> = before
        .keys()
        .chain(now.keys())
        .filter(|key| before.get(*key) != now.get(*key))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(differ.is_empty(), "the look wrote nothing into the old vault; changed: {differ:?}");
    assert_eq!((status.opens, status.why_not.as_deref()), (false, Some("moved")), "{status:?}");
    // Its day: nothing was written since the switch, and the old vault goes.
    let _clock = w.week_later();
    s.pass().await;
    assert!(w.in_catalogue(&old_root).is_empty() && s.course().await.is_none());
}

/// The look of a status reads the root for `can_undo` and keeps what it
/// found in the course. It does so in the lane of the course: while a
/// step runs (the lane is held) the look writes nothing — a look that
/// read the course before the step and wrote it after put the stage of
/// before back over a deletion begun.
#[tokio::test]
async fn a_look_writes_no_course_while_a_step_runs() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    // The root names a vault this device knows nothing of.
    let other = Manifest::new_vault_id();
    w.fake.put_object(MANIFEST_KEY, &foreign_manifest(&other).await);
    w.fake.put_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)), &foreign_manifest(&Manifest::new_vault_id()).await);
    assert!(!s.course().await.unwrap().root_other);

    let step = recreate::LANE.lock().await;
    s.here();
    look_app(s.app.handle()).await;
    assert!(!s.course().await.unwrap().root_other, "a step runs: the look wrote nothing into the course");
    drop(step);
    look_app(s.app.handle()).await;
    assert!(s.course().await.unwrap().root_other, "no step runs: the look keeps what the root names");
}

/// What the course keeps of the root of before is read whole before
/// anything is written: bytes that do not decode, or a manifest that does
/// not name the old vault, are never put in place of the pointer — the
/// new vault removed after that would leave the account with no vault.
#[tokio::test]
async fn a_root_of_before_that_is_not_kept_whole_is_never_put_back() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let kept = s.course().await.unwrap();
    let storage = w.fake.objects();
    let foreign = base64::engine::general_purpose::STANDARD.encode(foreign_manifest(&Manifest::new_vault_id()).await);
    for broken in ["", "not base64 at all", "bm90IGEgbWFuaWZlc3Q=", foreign.as_str()] {
        let mut c = kept.clone();
        c.root_before = broken.to_string();
        save(&s.db, &c).await.ok().unwrap();
        let refusal = s.undo(Some(true)).await.expect_err("nothing whole to put back");
        assert_eq!(refusal.code, words::ROOT_LOST, "{broken:?}: {refusal}");
        assert_eq!(w.fake.objects(), storage, "{broken:?}: nothing was written or removed");
        assert!(s.course().await.is_some() && s.bound().await.is_some());
    }
    save(&s.db, &kept).await.ok().unwrap();
    s.undo(None).await.expect("the root of before, whole");
    assert_eq!(w.root_names(), w.old);
}

/// The start is not taken back under a re-creation of the new vault that
/// runs on the same device: its catalogue would be left with nobody to
/// end it. Told with the word of a re-creation that runs, nothing touched.
#[tokio::test]
async fn a_start_is_not_taken_back_under_a_re_creation_that_runs_here() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    s.sync().await;
    {
        let _build = BuildBefore::on();
        s.recreate_start().await.expect("a re-creation by a build of before");
    }
    assert!(recreate::running(&s.db).await.unwrap());
    let storage = w.fake.objects();
    let refusal = s.undo(Some(true)).await.expect_err("a re-creation runs here");
    assert_eq!(refusal.code, recreate::words::RUNNING, "{refusal}");
    assert_eq!(w.fake.objects(), storage);
    let status = s.status().await;
    assert!(status.anew.is_some_and(|a| !a.can_undo), "not offered either");
    s.recreate_end().await;
    assert_eq!(s.undo(Some(true)).await.expect_err("made anew since").code, words::SUPERSEDED);
}

/// A device says it is there while the starter reads the old vault on its
/// day: the marks are read once more right before the deletion is
/// decided, and the vault stays.
#[tokio::test]
async fn a_mark_written_while_the_old_vault_is_read_keeps_it() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let late = format!("devices/0123456789abcdef0123456789abcdef/{MARK}");
    let before = w.old_objects();
    let _clock = w.week_later();
    {
        let (fake, key) = (w.fake.clone(), late.clone());
        let _hook = Hooked::at(move |step| {
            if step == 5 {
                fake.put_object(&key, b"{}");
            }
            false
        });
        s.pass().await;
    }
    let mut marked = before.clone();
    marked.insert(late.clone(), b"{}".to_vec());
    assert_eq!(w.old_objects(), marked, "nothing of the old vault went");
    assert_eq!(s.course().await.map(|c| (c.stage, c.paused)), Some((stage::SWITCHED.to_string(), paused::OLD_IN_USE.to_string())));
    w.fake.remove_object(&late);
    s.pass().await;
    assert!(w.old_objects().is_empty());
}

/// On its day the account takes no writes (its grace, suspended): the
/// person may not be able to take the start back or to move a device, and
/// nothing of the old vault goes until it does again.
#[tokio::test]
async fn an_account_that_takes_no_writes_keeps_the_old_vault() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let before = w.old_objects();
    let _clock = w.week_later();
    for state in ["grace", "suspended"] {
        w.fake.set_usage_state(Some(state));
        s.pass().await;
        assert_eq!(w.old_objects(), before, "{state}");
        assert_eq!(s.course().await.map(|c| c.paused), Some(paused::READ_ONLY.to_string()), "{state}");
    }
    w.fake.set_usage_state(None);
    s.pass().await;
    assert!(w.old_objects().is_empty());
    assert!(s.course().await.is_none());
}

/// The seven days are counted on the clock of the server as well as on
/// the clock of the device. The device makes the start with its clock
/// eight days behind the server's; the clock is set right, and by it the
/// day of the deletion has come at once — the old vault stays and the
/// start is still taken back, for the server counts one moment since the
/// switch. Nor does the clock of the server alone delete anything. Both:
/// it goes.
#[tokio::test]
async fn the_old_vault_goes_when_seven_days_passed_on_the_clock_of_the_server_too() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    const BEHIND: u64 = 8 * DAY;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    let clock = DeviceClock::ahead(-(BEHIND as i64));
    s.start(&manifest, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    assert!(c.switched_server > c.delete_at, "the server dates the switch: {} of {}", c.switched_server, c.switched_at);
    let before = w.old_objects();
    s.pass().await;
    assert_eq!(w.old_objects(), before);

    // The clock of the device is set right.
    drop(clock);
    s.pass().await;
    assert_eq!(w.old_objects(), before, "seven days have not passed on the server");
    let waits = s.course().await.expect("the course");
    assert_eq!((waits.stage.as_str(), waits.paused.as_str()), (stage::SWITCHED, ""));
    assert!(waits.delete_at > c.delete_at + BEHIND - DAY, "the day is told anew: {} after {}", waits.delete_at, c.delete_at);
    let status = s.status().await;
    assert!(status.anew.as_ref().is_some_and(|a| a.can_undo && a.delete_at == waits.delete_at), "{status:?}");

    // Seven days pass on the server; the device has not counted them.
    w.fake.skew_clock(WEEK as i64);
    s.pass().await;
    assert_eq!(w.old_objects(), before, "seven days have not passed on the device");
    assert!(s.course().await.is_some_and(|c| c.stage == stage::SWITCHED && c.paused.is_empty()));
    // And on the device.
    let _clock = DeviceClock::ahead(WEEK as i64);
    s.pass().await;
    assert!(w.old_objects().is_empty(), "{:?}", w.old_objects().keys());
    assert!(s.course().await.is_none());
}

/// The clock of the device is moved eight days forward after a start: the
/// old vault stays, and the start is taken back as on its first day.
#[tokio::test]
async fn a_clock_moved_forward_deletes_nothing_and_the_start_is_still_taken_back() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let old_root = w.fake.objects().remove(MANIFEST_KEY).unwrap();
    s.start(&s.offered().await, true, None).await.expect("the start");
    let before = w.old_objects();
    let _clock = DeviceClock::ahead(8 * DAY as i64);
    s.pass().await;
    assert_eq!(w.old_objects(), before, "the clock of the device alone deletes nothing");
    assert_eq!(s.course().await.map(|c| c.stage), Some(stage::SWITCHED.to_string()));
    s.undo(None).await.expect("the start is taken back");
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), old_root);
    assert_eq!(w.old_objects(), before);
}

/// An object written into the old vault after the switch — a device that
/// was in the middle of a cycle, an app of before — keeps the vault on its
/// day: the course waits with `old_in_use` until the person takes the
/// start back, or that object is gone.
#[tokio::test]
async fn a_write_into_the_old_vault_after_the_switch_keeps_it() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let late = "devices/0123456789abcdef0123456789abcdef/log/000000000042";
    w.fake.put_object(late, b"a sealed entry of the log of a device that was writing");
    let before = w.old_objects();
    let _clock = w.week_later();
    s.pass().await;
    assert_eq!(w.old_objects(), before, "a vault written after the switch is not deleted");
    assert_eq!(s.course().await.map(|c| c.paused), Some(paused::OLD_IN_USE.to_string()));
    w.fake.remove_object(late);
    s.pass().await;
    assert!(w.old_objects().is_empty());
    assert!(s.course().await.is_none());
}

/// A start that died after its switch and before this device was bound:
/// the next pass finds the root naming its catalogue and binds the device.
#[tokio::test]
async fn a_start_that_died_after_its_switch_goes_on() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let manifest = s.offered().await;
    for step in [3u8, 4] {
        let s = match step {
            3 => Dev::new(&w.fake, Stand::Secret(2, K2)).await,
            _ => w.stuck().await,
        };
        if step == 3 {
            // Each round starts from the old vault at the root.
            let refused = s.join().await.expect_err("stuck");
            assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
        }
        {
            let _dies = Hooked::at(move |at| at == step);
            let died = s.start(&manifest, true, None).await.expect_err("it died");
            assert!(died.message.contains("halted"), "{died}");
        }
        assert!(s.bound().await.is_none(), "step {step}");
        let c = s.course().await.expect("the course");
        assert_eq!(w.root_names(), c.catalogue, "step {step}: the root was switched");
        // Asked again before the pass: the course that stands goes on,
        // no second one is made beside it.
        let again = s.start(&manifest, true, None).await.expect_err("a course stands");
        assert_eq!(again.code, words::RUNNING, "step {step}: {again}");
        assert_eq!(s.course().await.map(|now| now.to_id), Some(c.to_id.clone()), "step {step}");
        s.pass().await;
        let c = s.course().await.expect("the course goes on");
        assert_eq!((c.stage.as_str(), c.bound), (stage::SWITCHED, true), "step {step}");
        assert!(c.delete_at > vault::now(), "step {step}");
        assert_eq!(s.bound().await.as_deref(), Some(c.to_id.as_str()), "step {step}");
        s.sync().await;
        // Taken back, for the next round.
        s.undo(Some(true)).await.expect("the undo");
        w.fake.age_objects(2 * DAY);
    }
}

/// On its day the old vault goes only on a root that names the vault
/// started anew: a root that names the old vault again, or anything else,
/// keeps every object of it, and the status says why the course waits.
#[tokio::test]
async fn the_old_vault_is_kept_while_the_root_names_something_else() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    let old_root = w.fake.objects().remove(MANIFEST_KEY).unwrap();
    s.start(&s.offered().await, true, None).await.expect("the start");
    let pointer = w.fake.objects().remove(MANIFEST_KEY).unwrap();
    let before = w.old_objects();
    let _clock = w.week_later();
    // Something put the manifest of the old vault back.
    w.fake.put_object(MANIFEST_KEY, &old_root);
    s.pass().await;
    assert_eq!(w.old_objects(), before, "the vault in use is not deleted");
    let c = s.course().await.expect("the course waits");
    assert_eq!((c.stage.as_str(), c.paused.as_str()), (stage::SWITCHED, paused::OLD_IN_USE));
    assert_eq!(s.status().await.anew.and_then(|a| a.paused).as_deref(), Some(paused::OLD_IN_USE));
    // The root names a vault this device knows nothing of.
    let other = Manifest::new_vault_id();
    w.fake.put_object(MANIFEST_KEY, &foreign_manifest(&other).await);
    w.fake.put_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)), &foreign_manifest(&Manifest::new_vault_id()).await);
    s.pass().await;
    assert_eq!(w.old_objects(), before);
    assert_eq!(s.course().await.unwrap().paused, paused::ELSEWHERE);
    // Nor is the start taken back over a root this device cannot tell.
    let storage = w.fake.objects();
    assert_eq!(s.undo(Some(true)).await.expect_err("the root is not this start's").code, words::SUPERSEDED);
    assert_eq!(w.fake.objects(), storage);
    assert!(s.course().await.is_some() && s.bound().await.is_some());
    // The storage does not answer.
    w.fake.fail_objects(Some(500));
    s.pass().await;
    assert_eq!(s.course().await.unwrap().paused, paused::OFFLINE);
    w.fake.fail_objects(None);
    assert_eq!(w.old_objects(), before);
    // The root names the vault started anew again: the old one goes.
    w.fake.remove_object(&format!("{}/{MANIFEST_KEY}", catalogue_of(&other)));
    w.fake.put_object(MANIFEST_KEY, &pointer);
    s.pass().await;
    assert!(w.old_objects().is_empty());
    assert!(s.course().await.is_none());
}

/// The old vault lives in a catalogue (it was made anew once): a start
/// anew leaves that catalogue whole for its seven days, a device of the
/// new vault never takes it for a re-creation of another device — a
/// «cancel on another device» took it away before, and with it the way
/// back — and on its day that catalogue alone goes.
#[tokio::test]
async fn an_old_vault_in_a_catalogue_waits_whole_and_goes_alone() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (old, old_root) = w.made_anew().await;
    let before = w.in_catalogue(&old_root);

    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    let refused = s.join().await.expect_err("no key of this device opens the vault");
    assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
    s.start(&s.offered().await, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    assert_eq!((c.old_id.as_str(), c.old_root.as_str()), (old.as_str(), old_root.as_str()));
    assert_eq!(w.root_names(), c.catalogue);
    assert_eq!(w.in_catalogue(&old_root), before, "the old vault is whole in its catalogue");
    s.sync().await;

    // A device of the new vault is asked to cancel «the re-creation of
    // another device»: the catalogue of the old vault is none. It joined a
    // moment ago and has not looked at its vault: what its origin says is
    // read when the cancel is asked.
    let d = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    d.join().await.unwrap();
    assert!(settings::get(&d.db, "cloud_vault_accepted").await.is_none(), "no look was made");
    for dev in [&d, &s] {
        dev.here();
        let _ = recreate::with_ground(dev.app.handle(), |g| Box::pin(recreate::cancel(g, true))).await;
        assert_eq!(w.in_catalogue(&old_root), before, "the old vault is not taken away");
    }
    assert_eq!(w.root_names(), c.catalogue);

    // On its day the catalogue of the old vault goes, and nothing else.
    let (new_vault, pointer) = (w.in_catalogue(&c.catalogue), w.fake.objects().remove(MANIFEST_KEY).unwrap());
    let _clock = w.week_later();
    s.pass().await;
    assert!(w.in_catalogue(&old_root).is_empty());
    assert_eq!(w.in_catalogue(&c.catalogue), new_vault);
    assert_eq!(w.fake.objects().remove(MANIFEST_KEY).unwrap(), pointer);
    assert_eq!(w.fake.objects().len(), new_vault.len() + 1);
    assert!(s.course().await.is_none());
    assert!(matches!(Engine::probe(config::build_storage(&config::load_config(&s.db).await).unwrap().as_ref()).await, Ok(Probe::Vault(_))));
}

/// The vault started anew is made anew in its turn (14.3) before the old
/// one has gone. The vault made from it still says what was replaced: the
/// catalogue of the old vault is of the line of its devices — also of one
/// that joined a moment ago and never looked — and a device bound to the
/// old vault that meets it is told that its vault was replaced, not that
/// the storage was rolled back.
#[tokio::test]
async fn a_vault_made_from_the_new_one_still_says_what_was_replaced() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let (old, old_root) = w.made_anew().await;
    let before = w.in_catalogue(&old_root);
    let s = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    let refused = s.join().await.expect_err("no key of this device opens the vault");
    assert!(refused.to_string().contains(vault::words::OTHER_SECRET), "{refused}");
    s.start(&s.offered().await, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    s.sync().await;
    // The starter makes its vault anew (a build of before: this one
    // refuses while the old vault waits); the catalogue of the old vault
    // is no re-creation of another device to it.
    s.recreate_as_before().await;
    let (made, made_root) = (s.bound().await.unwrap(), config::load_root(&s.db).await);
    assert_ne!(made, c.to_id);
    assert_eq!(w.root_names(), made_root);
    assert!(w.in_catalogue(&c.catalogue).is_empty(), "the vault started anew went with its re-creation");
    assert_eq!(w.in_catalogue(&old_root), before, "the old vault waits for its day");
    let vmk = Vmk::from_base64(&config::load_binding(&s.db).await.unwrap().vmk_b64).unwrap();
    let raw: Arc<dyn Storage> = Arc::from(config::build_storage(&config::load_config(&s.db).await).unwrap());
    let there = recreate::rooted(&raw, &made_root).ok().unwrap();
    let origin = Engine::origin_in(there.as_ref(), &vmk, &made).await.unwrap().expect("an origin");
    assert_eq!(origin.kind, origin::kind::MOVED);
    let replaced = origin.replaced.expect("what was replaced goes on");
    assert_eq!((replaced.vault_id.as_str(), replaced.root.as_str()), (old.as_str(), old_root.as_str()));
    assert!(replaced.root_before.is_some());

    // A device that joined the vault made anew a moment ago is asked to
    // cancel «the re-creation of another device».
    let d = Dev::new(&w.fake, Stand::Secret(2, K2)).await;
    d.join().await.unwrap();
    d.here();
    let _ = recreate::with_ground(d.app.handle(), |g| Box::pin(recreate::cancel(g, true))).await;
    assert_eq!(w.in_catalogue(&old_root), before, "the old vault is not taken away");

    // The device bound to the old vault comes back, confirmed.
    w.a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let refused = w.a.cycle().await.expect_err("its vault was replaced");
    assert!(refused.to_string().contains(vault::words::STARTED_ANEW), "{refused}");
    assert_eq!(w.a.bound().await.as_deref(), Some(old.as_str()));
}

/// What the origin of the new vault says of the vault it replaced is kept
/// by every device that read it: an origin written again without it, or
/// one that is gone, gets it back from a holder — with the manifest of
/// the root of before.
#[tokio::test]
async fn what_was_replaced_is_put_back_into_an_origin_that_lost_it() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let s = w.stuck().await;
    s.start(&s.offered().await, true, None).await.expect("the start");
    let c = s.course().await.unwrap();
    let vmk = Vmk::from_base64(&config::load_binding(&s.db).await.unwrap().vmk_b64).unwrap();
    let raw: Arc<dyn Storage> = Arc::from(config::build_storage(&config::load_config(&s.db).await).unwrap());
    let engine = Engine::with_key(recreate::rooted(&raw, &c.catalogue).ok().unwrap(), &vmk, &c.to_id, "x");
    let said = engine.read_origin().await.unwrap().and_then(|o| o.replaced).expect("what was replaced");
    assert!(said.root_before.is_some());
    // Written again by a build that does not know the field.
    let mut without = engine.read_origin().await.unwrap().unwrap();
    without.replaced = None;
    engine.write_origin(&without).await.unwrap();
    assert!(s.status().await.opens);
    assert_eq!(engine.read_origin().await.unwrap().and_then(|o| o.replaced), Some(said.clone()));
    // The object is gone.
    w.fake.remove_object(&format!("{}/{}", catalogue_of(&c.catalogue), origin::ORIGIN_KEY));
    assert!(s.status().await.opens);
    let again = engine.read_origin().await.unwrap().expect("the origin written again");
    assert_eq!((again.kind.as_str(), again.seal.is_some(), again.replaced), (origin::kind::BORN, true, Some(said)));
}

/// A status asked while a look holds the lane (the pass of a course, a
/// cycle that moved the device) answers at once with what is known, and
/// the look the person asked for follows in the background. Behind the
/// lane it waited up to a minute after a switch, the card empty meanwhile
/// (QA 2026-12-10, R4-5).
#[tokio::test]
async fn a_status_asked_behind_a_look_answers_at_once() {
    use std::sync::atomic::Ordering;
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let known = w.a.status().await;
    let held = vault::LANE.lock().await;
    let answer = tokio::time::timeout(Duration::from_secs(5), vault::cloud_vault_status(w.a.handle()))
        .await
        .expect("no wait behind the look that runs")
        .unwrap();
    assert_eq!(answer, known);
    assert!(vault::ASKED_LATER.load(Ordering::SeqCst), "the look asked for waits behind it");
    drop(held);
    for _ in 0..200 {
        if !vault::ASKED_LATER.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!vault::ASKED_LATER.load(Ordering::SeqCst), "the look asked for ran once the lane was free");
}

/// №12 of the review of 2026-12-12, over the app: the look the screen asks
/// for (`cloud_vault_status`) reads from the box of this device, at each
/// look, the words in force, their shares and whether trusted people are
/// set up here, and leads through the four steps by them: the step after
/// turning the people off follows at once (`Social::disable` deletes their
/// set from the box), new words of which no share went out lead to the
/// re-encryption, and the re-encryption made by the app to setting them up
/// again.
#[tokio::test]
async fn the_steps_of_the_trusted_people_follow_the_box_at_each_look() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let a = &w.a;
    vault::note_exposed(&a.db, &w.old, vault::exposed::ESCROW_SHARES).await;
    let words = |generation: u32, shared: bool| async move {
        let rk = veydan_recovery::RecoveryKey::generate().unwrap();
        let address = crate::escrow::address_of_key(&rk).unwrap();
        crate::escrow::save_rk(a.boxed.as_ref(), &rk, generation).await.unwrap();
        match shared {
            // Dealt classically to the trusted people.
            true => crate::escrow::mark_set(a.boxed.as_ref(), &address, false).await.unwrap(),
            false => crate::escrow::mark_shares(a.boxed.as_ref(), &address, false).await.unwrap(),
        }
    };
    let set = serde_json::json!({ "k": 2, "n": 3, "generation": 1, "people": [], "updated_at": 1 }).to_string();
    words(1, true).await;
    a.boxed.put(crate::social::KEY_TRUSTEES, set.as_bytes()).await.unwrap();
    let step = |s: VaultStatus| (s.remedy, s.trusted_step);
    let reissue = Some(vault::remedy::REISSUE_WORDS.to_string());
    assert_eq!(step(a.status().await), (reissue.clone(), 1));

    a.boxed.delete(crate::social::KEY_TRUSTEES).await.unwrap();
    assert_eq!(step(a.status().await), (reissue.clone(), 2), "the next look, at once");
    words(2, false).await;
    assert_eq!(step(a.status().await), (Some(vault::remedy::RECREATE.to_string()), 3));

    a.recreate_start().await.expect("the re-encryption");
    assert_eq!(a.status().await.trusted_step, 3, "while it runs");
    a.sync().await;
    let status = a.status().await;
    assert!(status.closed && status.warning.is_none(), "{status:?}");
    assert_eq!(status.trusted_step, 4);
    a.boxed.put(crate::social::KEY_TRUSTEES, set.as_bytes()).await.unwrap();
    assert_eq!(a.status().await.trusted_step, 0, "set up again: done");
}

/// The people of the account as the messenger gives them to the module:
/// three approved contacts, who of them published a key record, and what
/// went to them.
#[derive(Default)]
struct People {
    records: std::sync::Mutex<std::collections::HashSet<String>>,
    sent: std::sync::Mutex<Vec<(String, String, bool)>>,
}

impl People {
    const NAMES: [([u8; 32], &'static str); 3] = [([0x11; 32], "Ann"), ([0x22; 32], "Ben"), ([0x33; 32], "Cid")];

    fn key(nsec: [u8; 32]) -> String {
        crate::nip98::hex(&veydan_recovery::rk::npub_of(&nsec).unwrap())
    }

    fn record(&self, who: &str) {
        self.records.lock().unwrap().insert(who.to_string());
    }

    fn sent(&self) -> Vec<(String, String, bool)> {
        self.sent.lock().unwrap().clone()
    }
}

impl veydan_shell::seams::PeerNotes for People {
    fn send<'a>(&'a self, note: veydan_shell::seams::Note, peer: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.sent.lock().unwrap().push((note.t, peer.to_string(), note.hybrid));
            Ok(())
        })
    }
    fn send_own(&self, _: veydan_shell::seams::Note) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn send_to_key<'a>(&'a self, note: veydan_shell::seams::Note, pubkey: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.sent.lock().unwrap().push((note.t, pubkey.to_string(), false));
            Ok(())
        })
    }
    fn listen_as(&self, _: veydan_shell::seams::TempKey) -> SeamFuture<'_, tokio::sync::mpsc::Receiver<veydan_shell::seams::Note>> {
        Box::pin(async { Ok(tokio::sync::mpsc::channel(1).1) })
    }
    fn seal_form<'a>(&'a self, peer: &'a str, _wait: bool) -> SeamFuture<'a, bool> {
        // The relays answer: a record, or none at all.
        Box::pin(async move { Ok(self.records.lock().unwrap().contains(peer)) })
    }
    fn send_sealed<'a>(&'a self, mut note: veydan_shell::seams::Note, peer: &'a str, hybrid_only: bool) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            let hybrid = self.records.lock().unwrap().contains(peer);
            if hybrid_only && !hybrid {
                return Err(CloudError::new(code::BAD_REQUEST, "no key record: not sent"));
            }
            note.hybrid = hybrid;
            self.send(note, peer).await?;
            Ok(hybrid)
        })
    }
}

impl veydan_shell::seams::Contacts for People {
    fn approved(&self) -> SeamFuture<'_, Vec<veydan_shell::seams::ApprovedContact>> {
        Box::pin(async {
            Ok(Self::NAMES
                .iter()
                .map(|(nsec, name)| veydan_shell::seams::ApprovedContact { pubkey: Self::key(*nsec), name: name.to_string() })
                .collect())
        })
    }
}

/// Row 262 of §11 of the plan, variant A (the owner, 2026-12-12), through
/// the four steps: the vault leaves the way of trusted people dealt before
/// the protection (steps 1–3 as the box says them, as above), and step 4
/// sets them up again through the real commands of the screen
/// (`cloud_trustees_need_update`, `cloud_trustees_setup`) on an account
/// with the protection. Cid's app is before the protection (no key
/// record): the setup is refused naming him, nothing leaves and nothing is
/// written, the vault stays closed and step 4 stands — the circle of the
/// four steps does not begin again. Cid updates: the setup goes, every
/// share hybrid, and the steps end with the vault closed.
#[tokio::test]
async fn step_four_takes_only_people_with_a_key_record_and_ends_once_they_update() {
    let _turn = TURN.lock().await;
    let w = World::new(Stand::Secret(1, K1)).await;
    let a = &w.a;
    let lock = veydan_lock::Lock::new(a.db.clone());
    lock.open_default().await.unwrap();
    lock.set(Some("4821".into()), None, Some("pin".into()), None).await.unwrap();
    a.app.manage(lock);
    a.app.manage(crate::recovery::Lane::default());
    let people = Arc::new(People::default());
    let notes: Arc<dyn veydan_shell::seams::PeerNotes> = people.clone();
    veydan_shell::provide::<dyn veydan_shell::seams::PeerNotes, _, _>(a.app.handle(), notes);
    let contacts: Arc<dyn veydan_shell::seams::Contacts> = people.clone();
    veydan_shell::provide::<dyn veydan_shell::seams::Contacts, _, _>(a.app.handle(), contacts);
    let api: Arc<dyn crate::api::CloudApi> = Arc::new(w.fake.client());
    veydan_shell::provide::<dyn crate::api::CloudApi, _, _>(a.app.handle(), api);
    let [ann, ben, cid] = People::NAMES.map(|(nsec, _)| People::key(nsec));
    people.record(&ann);
    people.record(&ben);

    // Steps 1–3, as the box and the vault say them (the test above).
    vault::note_exposed(&a.db, &w.old, vault::exposed::ESCROW_SHARES).await;
    let rk = veydan_recovery::RecoveryKey::generate().unwrap();
    crate::escrow::save_rk(a.boxed.as_ref(), &rk, 1).await.unwrap();
    crate::escrow::mark_set(a.boxed.as_ref(), &crate::escrow::address_of_key(&rk).unwrap(), false).await.unwrap();
    let set = serde_json::json!({ "k": 2, "n": 3, "generation": 1, "people": [], "updated_at": 1 }).to_string();
    a.boxed.put(crate::social::KEY_TRUSTEES, set.as_bytes()).await.unwrap();
    assert_eq!(a.status().await.trusted_step, 1);
    a.boxed.delete(crate::social::KEY_TRUSTEES).await.unwrap();
    assert_eq!(a.status().await.trusted_step, 2);
    let rk = veydan_recovery::RecoveryKey::generate().unwrap();
    let address = crate::escrow::address_of_key(&rk).unwrap();
    // In the app the module has one box, the lock's `cloud`; this harness
    // gives the side of the people and the vault a box of its own (the seam
    // `LockBox`), and the side of the words (`recovery`) reads the lock's.
    // The new words go into both, as they stand in the one.
    let lock_box = veydan_shell::seams::lock_box(a.app.handle(), crate::escrow::BOX);
    for boxed in [a.boxed.as_ref() as &dyn veydan_shell::seams::LockBox, lock_box.as_ref()] {
        crate::escrow::save_rk(boxed, &rk, 2).await.unwrap();
        crate::escrow::note_top(boxed, 2).await.unwrap();
        crate::escrow::mark_shares(boxed, &address, false).await.unwrap();
        // The escrow of the new words carried the secret, as on an account
        // with the protection.
        crate::escrow::mark_carried(boxed, &address).await.unwrap();
    }
    assert_eq!(a.status().await.trusted_step, 3);
    a.recreate_start().await.expect("the re-encryption");
    a.sync().await;
    let status = a.status().await;
    assert!(status.closed && status.exposed.is_empty() && status.remedy.is_none(), "{status:?}");
    assert_eq!(status.trusted_step, 4);

    // Step 4 opens the picker, not new words for the trusted people: the
    // words carried the secret, and that alone asks for none.
    let words = crate::recovery::cloud_recovery_status(a.handle()).await.unwrap();
    assert!(words.issued && !words.shares_need_reissue, "{words:?}");

    // Step 4, Cid not updated: named before the button, refused by it.
    let chosen = crate::social::cloud_contacts_approved(a.handle()).await.unwrap();
    let keys: Vec<String> = chosen.iter().map(|p| p.pubkey.clone()).collect();
    let named = crate::social::cloud_trustees_need_update(keys.clone(), a.handle()).await.unwrap();
    assert_eq!(named, std::slice::from_ref(&cid));
    let (objects, kept) = (w.fake.objects(), a.boxed.kept());
    let refused = crate::social::cloud_trustees_setup(2, chosen.clone(), a.handle()).await.expect_err("Cid has no key record");
    assert_eq!(refused.code, crate::social::words::TRUSTEE_NEEDS_UPDATE, "{refused}");
    assert!(refused.message.contains(&cid) && !refused.message.contains(&ann), "{refused}");
    assert!(people.sent().is_empty(), "nothing went to anybody");
    assert_eq!(w.fake.objects(), objects, "no escrow written");
    assert_eq!(a.boxed.kept(), kept, "nothing written into the box");
    let status = a.status().await;
    assert!(status.closed && status.exposed.is_empty() && status.remedy.is_none(), "{status:?}");
    assert_eq!(status.trusted_step, 4, "step 4 stands: the people are still to be set up");

    // Cid updated: nobody is named, every share leaves hybrid, the steps end.
    people.record(&cid);
    assert!(crate::social::cloud_trustees_need_update(keys, a.handle()).await.unwrap().is_empty());
    let set = crate::social::cloud_trustees_setup(2, chosen, a.handle()).await.expect("set up");
    assert!(set.configured && set.k == 2 && set.n == 3, "{set:?}");
    let shares: Vec<bool> = people.sent().into_iter().filter(|(t, _, _)| t == crate::social::T_SHARE).map(|(_, _, h)| h).collect();
    assert_eq!(shares, [true; 3], "every share hybrid");
    // The setup announced the set in the escrow of the words, and the
    // secret stays under them: no share left classically.
    let escrow = crate::escrow::load_state(lock_box.as_ref()).await.unwrap().expect("the escrow written");
    assert!(escrow.address == address && escrow.pq_generation > 0, "{escrow:?}");
    assert!(crate::recovery::cloud_recovery_status(a.handle()).await.unwrap().escrow_pq_withheld.is_none());
    let status = a.status().await;
    assert!(status.closed && status.exposed.is_empty() && status.remedy.is_none(), "{status:?}");
    assert_eq!(status.trusted_step, 0, "the steps are done");
}
