// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! QA 2026-12-10, round 4 (R4): a device whose key was removed while it was
//! bound to no vault — a new key whose step of sync was skipped (the
//! automatic Cloud Free account, sync never on), or a last sync that met
//! `no_account` and left the binding — keeps the record of the key that
//! left (`sync_prev_account`) and a join pending for it (`step:
//! no_account`). The words of another account restored it as a clean
//! device and left the record; the first cycle under the account of the
//! words then made the switch over what the restore put in place: the
//! vault it joined left, the lock with the new secret released, and the
//! join after it brought back the lock of the vault with the old secret —
//! the person who chose «Задать новый» locked out.
//!
//! Here the restore, the link and the cycle after them run through their
//! real seams: `restore::restore` and `restore::enter` over the real lock,
//! `switch::leave_for` for the leave, `adopt_and_bind` for the key row,
//! and `veydan_sync_host::cycle` with the module `cloud` of sync
//! registered for the process — this file is a binary of its own, so the
//! other tests of the crate never see that module.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use veydan_cloud::escrow::{self, EscrowStore};
use veydan_cloud::restore::{self, adopt_and_bind, LockOutcome, NewSecret, RestoreEnv, Taken, Vault};
use veydan_core::{db, settings, BoxFuture, CmdResult, Core, Directory, Schema};
use veydan_lock::Lock;
use veydan_recovery::{AuthKey, Escrow, LockKey, RecoveryKey, RecoveryParams, SyncKeys};
use veydan_shell::seams::{code, CloudError, LockBox, PqCarried, SeamFuture, Signer};
use veydan_sync::{Engine, Hlc, LocalDir, LocalState, Op, RequestSigner, SignFuture, Vmk};
use veydan_sync_host::config::{self, Account, CloudCredentials};
use veydan_sync_host::switch::{self, Pending};
use veydan_sync_host::{join, Host, Plan, Registry, States, Step, SyncManager};
use zeroize::Zeroizing;

const LOCK: Schema = Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
const ROWS: &[&str] = &["password_vault", "setting", "label"];
const PLAN: Plan = Plan {
    collect: &[Step::rows("rows", None, "app", ROWS)],
    apply: &[Step::rows("rows", None, "app", ROWS)],
    late: &[],
};
/// The key of the account of the words (X).
const NSEC: [u8; 32] = [0x42; 32];
/// The secret of X's lock, which the person forgot.
const OLD: &str = "the password nobody remembers";
/// The secret set at the restore («Задать новый»).
const NEW_PIN: &str = "7777";
/// The account before (Y), whose key was removed here.
const BEFORE: &str = "aa00000000000000000000000000000000000000000000000000000000000000";
/// Veydan Cloud as the device has it: one host that does not answer.
const HOSTS: &str = r#"["http://127.0.0.1:9"]"#;
/// Y's notes, password and code of 2FA, never synced (labels here).
const OF_BEFORE: [&str; 3] = ["y-note", "y-password", "y-totp"];

/// One test at a time: the module `cloud` of sync is one for the process.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn account_of_the_words() -> String {
    hex(&veydan_recovery::rk::npub_of(&NSEC).unwrap())
}

/// vstore in memory: the escrows by their address.
#[derive(Default)]
struct Escrows(Mutex<HashMap<String, Vec<u8>>>);

impl EscrowStore for Escrows {
    fn put<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(address.to_string(), body.to_vec());
            Ok(())
        })
    }
    fn get<'a>(&'a self, auth: &'a AuthKey) -> SeamFuture<'a, Vec<u8>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .get(&auth.escrow_address())
                .cloned()
                .ok_or_else(|| CloudError::new(escrow::words::NOT_FOUND, "no escrow at the address"))
        })
    }
    fn head<'a>(&'a self, address: &'a str) -> SeamFuture<'a, Option<String>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().contains_key(address).then(|| "\"etag\"".to_string())) })
    }
    fn delete<'a>(&'a self, address: &'a str) -> SeamFuture<'a, bool> {
        Box::pin(async move { Ok(self.0.lock().unwrap().remove(address).is_some()) })
    }
}

/// The box `cloud` in memory.
#[derive(Default)]
struct MemoryBox(Mutex<HashMap<String, Vec<u8>>>);

impl LockBox for MemoryBox {
    fn get<'a>(&'a self, key: &'a str) -> SeamFuture<'a, Option<Zeroizing<Vec<u8>>>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().get(key).cloned().map(Zeroizing::new)) })
    }
    fn put<'a>(&'a self, key: &'a str, value: &'a [u8]) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(key.to_string(), value.to_vec());
            Ok(())
        })
    }
    fn delete<'a>(&'a self, key: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.0.lock().unwrap().remove(key);
            Ok(())
        })
    }
}

/// The lock of a device, where the hooks of sync find it.
struct Locked(Lock);

impl States for Locked {
    fn state(&self, ty: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        (ty == std::any::TypeId::of::<Lock>()).then_some(&self.0 as _)
    }
}

/// The identity of the messenger on a device: the nsec in the box
/// `messenger` of the lock, as `HostSecretStore` keeps it, and its public
/// half with the time it was put here.
type Identity = Arc<Mutex<Option<(String, i64)>>>;

/// The module `cloud` of sync: the account that signs now is the identity
/// of the device.
struct Module(Identity);

struct Signs;

impl RequestSigner for Signs {
    fn authorization<'a>(&'a self, _: &'a str, _: &'a str, _: Option<[u8; 32]>, _: u64) -> SignFuture<'a> {
        Box::pin(async { Ok("Nostr e30=".to_string()) })
    }
}

impl CloudCredentials for Module {
    fn signer(&self) -> Arc<dyn RequestSigner> {
        Arc::new(Signs)
    }
    fn refresh_hosts(&self) -> BoxFuture<'_, CmdResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn passphrase(&self) -> BoxFuture<'_, CmdResult<Zeroizing<String>>> {
        Box::pin(async { Ok(Zeroizing::new("derived".to_string())) })
    }
    fn account(&self) -> BoxFuture<'_, Option<Account>> {
        Box::pin(async move {
            self.0.lock().unwrap().clone().map(|(pubkey, since)| Account { pubkey, since: Some(since) })
        })
    }
}

struct Device {
    core: Core,
    locked: Arc<Locked>,
    sync: SyncManager,
    identity: Identity,
    vault_dir: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Device {
    async fn new(vault_dir: &std::path::Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(&dir.path().join(db::DB_FILE), &[veydan_core::SCHEMA, veydan_sync_host::SCHEMA, LOCK])
            .await
            .unwrap();
        let lock = Lock::new(pool.clone());
        lock.open_default().await.unwrap();
        let sync = SyncManager::new(Registry::new().finish(&PLAN).unwrap());
        sync.mark_ready();
        Self {
            core: Core::new(pool, dir.path().to_owned(), Directory::default()),
            locked: Arc::new(Locked(lock)),
            sync,
            identity: Arc::default(),
            vault_dir: vault_dir.to_owned(),
            _dir: dir,
        }
    }

    fn lock(&self) -> &Lock {
        &self.locked.0
    }

    fn host(&self) -> Host<'_> {
        Host::States(self.locked.as_ref())
    }

    fn registry(&self) -> &Registry {
        self.sync.registry()
    }

    async fn key_row(&self) -> Option<serde_json::Value> {
        let table = self.registry().table_of("password_vault").unwrap();
        veydan_sync_host::rows::read_row(&self.core.db, table, veydan_lock::ROW_ID).await.unwrap()
    }

    async fn label(&self, id: &str) {
        sqlx::query("INSERT INTO labels (key, kind, id, name) VALUES (?, 'tag', ?, ?)")
            .bind(format!("tag:{id}"))
            .bind(id)
            .bind(id)
            .execute(&self.core.db)
            .await
            .unwrap();
    }

    async fn labels(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM labels WHERE kind = 'tag'").fetch_all(&self.core.db).await.unwrap();
        ids.sort();
        ids
    }

    /// The state the removal of Y's key left (QA R4, steps 1–2): a key of
    /// Y made here after another account's key went, its step of sync
    /// skipped — the backend `cloud` put in place by the first start, sync
    /// never on, no binding, the join after the switch to Y pending at the
    /// person's step `no_account` —, Y's items made here and never synced,
    /// Y's key row without a lock, then Y's key removed (`key_left`).
    async fn left_by_a_key_never_synced(&self) {
        let db = &self.core.db;
        let mut cfg = config::load_config(db).await;
        cfg.backend = config::CLOUD_BACKEND.into();
        cfg.enabled = false;
        config::save_config(db, &cfg).await.unwrap();
        settings::set(db, config::CLOUD_HOSTS_KEY, HOSTS).await.unwrap();
        let pending = Pending {
            account: BEFORE.into(),
            at: 1,
            forgot: Default::default(),
            step: Some(switch::STEP_NO_ACCOUNT.into()),
            tried: 1,
        };
        settings::set_json(db, switch::PENDING_KEY, &pending).await.unwrap();
        self.lock().ensure_key().await.unwrap();
        for id in OF_BEFORE {
            self.label(id).await;
        }
        switch::remember_left(db, BEFORE).await.unwrap();
        assert!(config::load_binding(db).await.is_none());
        assert!(switch::unfinished(db).await);
    }

    /// A cycle of sync, as the scheduler starts it.
    async fn cycle(&self) -> CmdResult<Vec<String>> {
        veydan_sync_host::cycle(self.host(), &self.core, &self.sync).await
    }

    /// The device syncs with the folder of the vault from now on.
    async fn on_the_folder(&self) {
        let mut cfg = config::load_config(&self.core.db).await;
        cfg.backend = "folder".into();
        cfg.folder_path = self.vault_dir.to_string_lossy().into_owned();
        cfg.enabled = true;
        config::save_config(&self.core.db, &cfg).await.unwrap();
    }

    /// The secret `secret` opens the lock of this device.
    async fn opens(&self, secret: &str) -> bool {
        self.lock().lock();
        self.lock().unlock(secret).await.unwrap_or(false)
    }

    /// Nothing on the device owes or waits for a switch.
    async fn no_switch_owed(&self) -> bool {
        let db = &self.core.db;
        !switch::unfinished(db).await && switch::pending(db).await.is_none()
    }
}

impl RestoreEnv for Device {
    fn lock(&self) -> &Lock {
        &self.locked.0
    }
    fn db(&self) -> &sqlx::Pool<sqlx::Sqlite> {
        &self.core.db
    }
    fn has_identity(&self) -> BoxFuture<'_, Result<bool, CloudError>> {
        Box::pin(async move { Ok(self.identity.lock().unwrap().is_some()) })
    }
    fn open_vault<'a>(
        &'a self,
        _signer: Arc<dyn Signer>,
        sync: &'a SyncKeys,
        _pq: Option<&'a PqCarried>,
    ) -> BoxFuture<'a, Result<Taken, CloudError>> {
        Box::pin(async move {
            // Veydan Cloud is the folder of the test, taken as the app takes it.
            let storage = Box::new(LocalDir::new(&self.vault_dir));
            let took = veydan_cloud::vault::take(storage, &Vmk(sync.vmk), &sync.vault_id, "device-b", None).await?;
            Ok(Taken { engine: took.engine, sync: SyncKeys::cloud(took.vault_id, took.vmk.0), ancestors: took.ancestors, moves: took.moves })
        })
    }
    fn adopt_vault_key<'a>(&'a self, engine: &'a Engine, sync: &'a SyncKeys) -> BoxFuture<'a, Result<bool, CloudError>> {
        Box::pin(async move {
            // As the app: the settings of sync take the storage of the vault
            // and the hosts of Veydan Cloud, then the row is adopted.
            let db = &self.core.db;
            let mut cfg = config::load_config(db).await;
            escrow::apply_storage(&mut cfg, &sync.storage);
            cfg.enabled = true;
            config::save_config(db, &cfg).await.map_err(restore::app_error)?;
            settings::set(db, config::CLOUD_HOSTS_KEY, HOSTS).await.map_err(restore::app_error)?;
            adopt_and_bind(&self.host(), engine, &self.core, self.registry(), &Vmk(sync.vmk))
                .await
                .map_err(restore::app_error)
        })
    }
    fn import_identity<'a>(&'a self, nsec: &'a [u8; 32]) -> BoxFuture<'a, Result<(), CloudError>> {
        Box::pin(async move {
            self.lock()
                .secret_box("messenger")
                .put("identity.nsec", nsec)
                .await
                .map_err(|e| CloudError::new(code::LOCKED, format!("{e:?}")))?;
            let npub = hex(&veydan_recovery::rk::npub_of(nsec).unwrap());
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
            *self.identity.lock().unwrap() = Some((npub, now));
            Ok(())
        })
    }
    fn identity_key(&self) -> BoxFuture<'_, Result<Option<String>, CloudError>> {
        Box::pin(async move { Ok(self.identity.lock().unwrap().clone().map(|(npub, _)| npub)) })
    }
    fn leave_vault<'a>(&'a self, account: &'a str, keep: bool) -> BoxFuture<'a, Result<(), CloudError>> {
        Box::pin(async move {
            // As the app: no cycle runs while the device leaves.
            let _slot = self.sync.pause(join::SLOT_WAIT).await.expect("the slot of the cycle");
            switch::leave_for(&self.host(), &self.core, self.registry(), account, keep)
                .await
                .map(drop)
                .map_err(restore::app_error)
        })
    }
}

/// X: a vault whose key row is behind the lock of [`OLD`], and the escrow
/// of X under the words of that lock.
struct TheAccount {
    vault_dir: tempfile::TempDir,
    vmk: Vmk,
    vault_id: String,
    rk: RecoveryKey,
    row_vault_id: String,
    store: Escrows,
}

async fn the_account() -> TheAccount {
    let vault_dir = tempfile::tempdir().unwrap();
    let (engine, vmk) =
        Engine::create(Box::new(LocalDir::new(vault_dir.path())), "the passphrase of the vault", "device-a").await.unwrap();
    let vault_id = engine.vault_id().to_string();
    let a = Device::new(vault_dir.path()).await;
    let words = a.lock().set(Some(OLD.into()), None, None, None).await.unwrap().unwrap();
    let (key, row_vault_id) = a.lock().require_open().unwrap();
    let row = a.key_row().await.unwrap();
    let hlc = Hlc { wall_ms: 1_791_012_345_000, counter: 0, device_id: "device-a".into() };
    let op = Op { entity_type: "password_vault".into(), entity_id: veydan_lock::ROW_ID.into(), hlc, deleted: false, payload: row };
    engine.push(&mut LocalState::default(), vec![op]).await.unwrap();
    a.core.db.close().await;
    let rk = RecoveryKey::from_words(&words).unwrap();
    let escrow = Escrow {
        npub: veydan_recovery::rk::npub_of(&NSEC).unwrap(),
        created_at: 1_791_012_345,
        generation: 1,
        nsec: NSEC,
        sync: SyncKeys::cloud(vault_id.clone(), vmk.0),
        lock: Some(LockKey { vault_id: row_vault_id.clone(), vault_key: *key.to_bytes() }),
        recovery: RecoveryParams { k: 0, n: 0, generation: 1 },
    };
    let store = Escrows::default();
    store.put(&rk.escrow_auth().unwrap().escrow_address(), &escrow::seal(&rk, &escrow).await.unwrap()).await.unwrap();
    TheAccount { vault_dir, vmk, vault_id, rk, row_vault_id, store }
}

/// The key row of the lock as the vault holds it now, taken by a new
/// device as a join takes it: that device, and every other one, opens
/// with what it opens with.
async fn joined_anew(account: &TheAccount) -> Device {
    let c = Device::new(account.vault_dir.path()).await;
    let engine = Engine::with_key(Box::new(LocalDir::new(account.vault_dir.path())), &account.vmk, &account.vault_id, "device-c");
    adopt_and_bind(&c.host(), &engine, &c.core, c.registry(), &account.vmk).await.unwrap();
    c
}

/// R4 itself: the words of X restore the device with a new secret of the
/// lock. Y's items go with the restore, the device ends the switch, and
/// the cycle after it reads X's vault: nothing is erased again, the new
/// secret opens and the old one does not; then the new secret reaches the
/// vault, and a device that joins it later opens with the new secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_ends_the_switch_and_the_new_secret_of_the_lock_stays() {
    let _turn = TURN.lock().await;
    let account = the_account().await;
    let b = Device::new(account.vault_dir.path()).await;
    b.left_by_a_key_never_synced().await;
    config::register_sync_cloud_credentials(Arc::new(Module(b.identity.clone())));

    let secret = NewSecret { password: NEW_PIN.into(), kind: Some("pin".into()), hint: None, old: false };
    let restored =
        restore::restore(&b, &account.store, &MemoryBox::default(), &account.rk.words(), secret, Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
            .await
            .expect("restored");
    assert_eq!(restored.lock, LockOutcome::Kept, "«Замок принял новый ПИН или пароль; Recovery Key прежний.»");
    assert!(restored.vault_joined);
    assert!(b.labels().await.is_empty(), "nothing of Y is left to reach the vault of X");
    assert!(b.no_switch_owed().await, "the switch away from Y ended with the restore");
    assert_eq!(config::load_binding(&b.core.db).await.unwrap().vault_id, account.vault_id);
    // What X makes here after the restore.
    b.label("x-made").await;

    // The next cycle under X: no switch — it goes on to the storage, which
    // does not answer — and nothing of the restore is undone.
    let e = b.cycle().await.expect_err("the cycle reads Veydan Cloud, which does not answer");
    assert!(!e.to_string().contains(switch::WORD_SWITCH_WAITS), "{e}");
    assert_eq!(config::load_binding(&b.core.db).await.unwrap().vault_id, account.vault_id, "the vault of X stays joined");
    assert_eq!(b.labels().await, ["x-made"], "nothing erased again");
    assert!(b.no_switch_owed().await);
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id, "X's lock stays in place");
    assert!(b.lock().enabled().await);
    assert!(b.opens(NEW_PIN).await, "the new secret opens");
    assert!(!b.opens(OLD).await, "the old one does not");
    assert!(b.opens(NEW_PIN).await);
    b.lock().recovery_check(&account.rk.words()).await.unwrap();

    // The new secret reaches the vault: the first cycle reads it, the next
    // one sends what changed here.
    b.on_the_folder().await;
    b.cycle().await.expect("the vault read");
    b.cycle().await.expect("what changed here sent");
    // Nothing of Y reached the vault of X; what X made here did.
    let engine = Engine::with_key(Box::new(LocalDir::new(account.vault_dir.path())), &account.vmk, &account.vault_id, "reader");
    let labels: Vec<String> = join::read_vault(&engine)
        .await
        .unwrap()
        .latest
        .into_iter()
        .filter(|op| op.entity_type == veydan_sync_host::LABEL_ENTITY)
        .map(|op| op.entity_id)
        .collect();
    assert!(labels.iter().any(|id| id.contains("x-made")), "{labels:?}");
    assert!(!labels.iter().any(|id| OF_BEFORE.iter().any(|y| id.contains(y))), "{labels:?}");
    let c = joined_anew(&account).await;
    assert_eq!(c.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    assert!(c.opens(NEW_PIN).await, "a device that joins later opens with the new secret");
    assert!(!c.opens(OLD).await, "not with the old one");
    c.core.db.close().await;
    b.core.db.close().await;
}

/// The same device restored without the vault («Продолжить без
/// хранилища»): the lock is set up from the escrow with the new secret, and
/// the cycle after it does not take it away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_without_the_vault_ends_the_switch_and_keeps_the_new_secret() {
    let _turn = TURN.lock().await;
    let account = the_account().await;
    let b = Device::new(account.vault_dir.path()).await;
    b.left_by_a_key_never_synced().await;
    config::register_sync_cloud_credentials(Arc::new(Module(b.identity.clone())));
    let secret = NewSecret { password: NEW_PIN.into(), kind: Some("pin".into()), hint: None, old: false };
    let restored =
        restore::restore(&b, &account.store, &MemoryBox::default(), &account.rk.words(), secret, Vault::Skip, &escrow::ClassicalAnswers::default(), &|_| {})
            .await
            .expect("restored without the vault");
    assert_eq!(restored.lock, LockOutcome::Reinstalled);
    assert!(b.labels().await.is_empty());
    assert!(b.no_switch_owed().await, "the join pending for Y went with the switch");
    let _ = b.cycle().await;
    assert!(b.no_switch_owed().await);
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id, "the lock of X from the escrow stays");
    assert!(b.opens(NEW_PIN).await);
    assert!(!b.opens(OLD).await);
    b.core.db.close().await;
}

/// The same on a link: the account that comes enters its vault, the switch
/// away from Y ends with it, and the cycle after it keeps the lock that
/// came, opened with the secret of the old device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_ends_the_switch_and_the_cycle_after_it_keeps_the_lock() {
    let _turn = TURN.lock().await;
    let account = the_account().await;
    let d = Device::new(account.vault_dir.path()).await;
    d.left_by_a_key_never_synced().await;
    config::register_sync_cloud_credentials(Arc::new(Module(d.identity.clone())));
    let sync = SyncKeys::cloud(account.vault_id.clone(), account.vmk.0);
    restore::enter(&d, &Zeroizing::new(NSEC), &sync, None, Some(OLD)).await.expect("entered");
    // The link takes the identity over after it entered.
    d.import_identity(&NSEC).await.unwrap();
    assert!(d.labels().await.is_empty(), "nothing of Y is left to reach the vault of X");
    assert!(d.no_switch_owed().await);
    d.label("x-made").await;

    let e = d.cycle().await.expect_err("the cycle reads Veydan Cloud, which does not answer");
    assert!(!e.to_string().contains(switch::WORD_SWITCH_WAITS), "{e}");
    assert_eq!(config::load_binding(&d.core.db).await.unwrap().vault_id, account.vault_id);
    assert_eq!(d.labels().await, ["x-made"]);
    assert_eq!(d.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    assert!(d.lock().enabled().await, "the lock of X that came stays");
    assert!(d.opens(OLD).await);
    d.core.db.close().await;
}

/// A key of X typed here, then confirmed by a link (F16), while the switch
/// away from Y has not ended (it waits, or the cycle has not come yet): the
/// link ends it before it enters, so no switch comes after the vault sent
/// and takes what came.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_to_the_key_typed_here_ends_the_switch_first() {
    let _turn = TURN.lock().await;
    let account = the_account().await;
    let d = Device::new(account.vault_dir.path()).await;
    d.left_by_a_key_never_synced().await;
    config::register_sync_cloud_credentials(Arc::new(Module(d.identity.clone())));
    d.import_identity(&NSEC).await.unwrap();
    assert_eq!(d.identity_key().await.unwrap(), Some(account_of_the_words()));
    let sync = SyncKeys::cloud(account.vault_id.clone(), account.vmk.0);
    restore::enter(&d, &Zeroizing::new(NSEC), &sync, None, Some(OLD)).await.expect("entered");
    assert!(d.labels().await.is_empty());
    assert!(d.no_switch_owed().await);
    let e = d.cycle().await.expect_err("the cycle reads Veydan Cloud, which does not answer");
    assert!(!e.to_string().contains(switch::WORD_SWITCH_WAITS), "{e}");
    assert_eq!(config::load_binding(&d.core.db).await.unwrap().vault_id, account.vault_id);
    assert_eq!(d.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    assert!(d.opens(OLD).await);
    d.core.db.close().await;
}
