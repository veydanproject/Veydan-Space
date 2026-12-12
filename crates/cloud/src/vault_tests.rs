// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The sync vault under the passphrase v2, against a folder for the
//! storage and a messenger in memory: no network. The tests are those of
//! internal/cloud-recovery.md 14.10 that belong to delivery 5а-1.

use super::*;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use tokio::sync::mpsc;
use veydan_shell::seams::{PqAdopted, PqCarried, SeamFuture, WireEvent};
use veydan_shell::sync_config::VaultBinding;
use veydan_sync::LocalDir;

pub(crate) const NSEC: [u8; 32] = [0x42; 32];
/// The labels `vault/1` of three secrets, as the messenger would give them.
pub(crate) const K1: [u8; 32] = [0x51; 32];
pub(crate) const K2: [u8; 32] = [0x52; 32];
const K3: [u8; 32] = [0x53; 32];
const KX: [u8; 32] = [0x5f; 32];

fn npub() -> [u8; 32] {
    rk::npub_of(&NSEC).expect("npub")
}

/// The passphrase of before of the account.
fn v1() -> Zeroizing<String> {
    rk::sync_vault_passphrase(&NSEC)
}

/// The passphrase v2 of the account for a vault, by the function of
/// crates/recovery the golden file checks.
fn v2(key: &[u8; 32], generation: u32, vault_id: &str) -> Zeroizing<String> {
    let id = rk::vault_id_bytes(vault_id).expect("id");
    rk::sync_vault_passphrase_v2(key, &rk::sync_vault_classical(&NSEC), &npub(), generation, &id)
}

/// A signer that derives as the messenger does and signs nothing.
pub(crate) struct TestSigner;

impl Signer for TestSigner {
    fn pubkey(&self) -> SeamFuture<'_, String> {
        Box::pin(async { Ok(crate::nip98::hex(&npub())) })
    }
    fn nip98<'a>(&'a self, _: &'a str, _: &'a str, _: Option<[u8; 32]>) -> SeamFuture<'a, WireEvent> {
        Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "nothing is signed here")) })
    }
    fn nip44_encrypt<'a>(&'a self, _: &'a str, _: &'a [u8]) -> SeamFuture<'a, Vec<u8>> {
        Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "nip44")) })
    }
    fn nip44_decrypt<'a>(&'a self, _: &'a str, _: &'a [u8]) -> SeamFuture<'a, Zeroizing<Vec<u8>>> {
        Box::pin(async { Err(CloudError::new(code::NOT_SUPPORTED, "nip44")) })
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

/// How a device stands to the post-quantum secret of its account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stand {
    /// No secret and no record.
    None,
    /// A record of this generation, and no secret here.
    Unconfirmed(u32),
    /// The holder: the generation and the label `vault/1` of the secret.
    Secret(u32, [u8; 32]),
}

/// The messenger's side of the secret: what the device believes, and what
/// the relays would answer now (`None`: nobody answers).
pub(crate) struct FakePq {
    local: Mutex<Stand>,
    relays: Mutex<Option<Stand>>,
    pub(crate) earlier: Mutex<Vec<(u32, [u8; 32])>>,
    /// The generation a reset for a leak made on this device.
    leak_before: Mutex<Option<u32>>,
    /// The relays are down: `look` hears nothing and answers what is kept,
    /// as the messenger's does (`pq_look` drops the silence, fourth review,
    /// C3); `fresh` says nobody answered.
    pub(crate) look_fails: AtomicBool,
    /// The messenger does not answer what it holds (`held` errs).
    held_fails: AtomicBool,
    /// The question of `fresh` fails before any relay is asked: the
    /// messenger is not there, its store does not read.
    fresh_errs: AtomicBool,
    /// No copy of the secret lives outside this device. Otherwise a key
    /// backup of it was issued, as on the devices of the tests of before
    /// the wrap of the manifest waited for one.
    pub(crate) no_copy: AtomicBool,
    /// The record of the secret held has not come back from the relays.
    pub(crate) unsettled: AtomicBool,
    looks: AtomicUsize,
    freshes: AtomicUsize,
    /// How many times the keys of the passphrase v2 were asked for: each
    /// probe of a manifest asks once.
    keyed: AtomicUsize,
    noted: Mutex<Option<VaultNote>>,
}

impl FakePq {
    fn held_now(&self) -> PqHeld {
        match *self.local.lock().unwrap() {
            Stand::None => PqHeld::None,
            Stand::Unconfirmed(record_generation) => PqHeld::Unconfirmed { record_generation },
            Stand::Secret(generation, key) => {
                PqHeld::Secret(PqCarried { generation, secret: Zeroizing::new(key) })
            }
        }
    }

    /// The relays answer: the device believes them from now on. They tell
    /// of a record, never give the secret: a device that does not hold
    /// the one they name stands to be confirmed (fifth review, B).
    fn hear(&self) -> bool {
        let Some(stand) = *self.relays.lock().unwrap() else {
            return false;
        };
        let mut local = self.local.lock().unwrap();
        *local = match (stand, *local) {
            (Stand::Secret(generation, key), Stand::Secret(held, mine)) if (held, mine) == (generation, key) => stand,
            (Stand::Secret(generation, _), _) => Stand::Unconfirmed(generation),
            (stand, _) => stand,
        };
        true
    }

    pub(crate) fn set(&self, local: Stand, relays: Option<Stand>) {
        *self.local.lock().unwrap() = local;
        *self.relays.lock().unwrap() = relays;
    }

    /// A reset for a leak was made on this device: the keys of the
    /// generations before `floor` are never tried by a join.
    pub(crate) fn leak(&self, floor: Option<u32>) {
        *self.leak_before.lock().unwrap() = floor;
    }

    /// How many times the relays were asked, by `look` and by `fresh`.
    pub(crate) fn asked(&self) -> (usize, usize) {
        (self.looks.load(Ordering::SeqCst), self.freshes.load(Ordering::SeqCst))
    }

    fn note(&self) -> VaultNote {
        self.noted.lock().unwrap().clone().expect("the messenger was told")
    }

    /// The last note told, if any.
    pub(crate) fn noted(&self) -> Option<VaultNote> {
        self.noted.lock().unwrap().clone()
    }
}

impl PqAccount for FakePq {
    fn account(&self) -> SeamFuture<'_, String> {
        Box::pin(async { Ok(crate::nip98::hex(&npub())) })
    }
    fn held(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move {
            if self.held_fails.load(Ordering::SeqCst) {
                return Err(CloudError::new(code::NOT_SUPPORTED, "the messenger is not ready"));
            }
            Ok(self.held_now())
        })
    }
    fn look(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move {
            self.looks.fetch_add(1, Ordering::SeqCst);
            if !self.look_fails.load(Ordering::SeqCst) {
                self.hear();
            }
            Ok(self.held_now())
        })
    }
    fn adopt(&self, _: PqCarried) -> SeamFuture<'_, PqAdopted> {
        Box::pin(async { Ok(PqAdopted::Installed) })
    }
    fn changes(&self) -> SeamFuture<'_, mpsc::Receiver<()>> {
        Box::pin(async { Ok(mpsc::channel(1).1) })
    }
    fn escrow_noted<'a>(&'a self, _: u32, _: Option<&'a str>) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn escrow_replaced(&self) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn vault_keys(&self) -> SeamFuture<'_, VaultKeys> {
        Box::pin(async move {
            self.keyed.fetch_add(1, Ordering::SeqCst);
            let key = |&(generation, key): &(u32, [u8; 32])| VaultKey { generation, key: Zeroizing::new(key) };
            let current = match *self.local.lock().unwrap() {
                Stand::Secret(generation, k) => Some(key(&(generation, k))),
                _ => None,
            };
            // As the messenger's (`pq_vault_keys`): a device that holds no
            // secret now gives no earlier one either.
            let earlier = match current {
                Some(_) => self.earlier.lock().unwrap().iter().map(key).collect(),
                None => Vec::new(),
            };
            Ok(VaultKeys {
                current,
                earlier,
                leak_before: *self.leak_before.lock().unwrap(),
            })
        })
    }
    fn fresh(&self) -> SeamFuture<'_, Option<PqHeld>> {
        Box::pin(async move {
            self.freshes.fetch_add(1, Ordering::SeqCst);
            if self.fresh_errs.load(Ordering::SeqCst) {
                return Err(CloudError::new(code::NOT_SUPPORTED, "the messenger is not ready"));
            }
            if self.look_fails.load(Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(self.hear().then(|| self.held_now()))
        })
    }
    fn vault_noted<'a>(&'a self, note: &'a VaultNote) -> SeamFuture<'a, ()> {
        *self.noted.lock().unwrap() = Some(note.clone());
        Box::pin(async { Ok(()) })
    }
    fn settled(&self) -> SeamFuture<'_, bool> {
        Box::pin(async move { Ok(!self.unsettled.load(Ordering::SeqCst)) })
    }
    fn settled_as<'a>(&'a self, mark: &'a str) -> SeamFuture<'a, bool> {
        // Of the secret it holds now, and of no other.
        Box::pin(async move {
            let holds = match *self.local.lock().unwrap() {
                Stand::Secret(_, secret) => mark_of(&secret) == mark,
                _ => false,
            };
            Ok(holds && !self.unsettled.load(Ordering::SeqCst))
        })
    }
    fn backup_generation(&self) -> SeamFuture<'_, Option<u32>> {
        Box::pin(async move { Ok((!self.no_copy.load(Ordering::SeqCst)).then_some(u32::MAX)) })
    }
    fn key_mark<'a>(&'a self, pq: &'a PqCarried) -> SeamFuture<'a, Option<String>> {
        Box::pin(async move { Ok(Some(mark_of(&pq.secret))) })
    }
}

/// What the messenger of the tests names the key of a secret by.
pub(crate) fn mark_of(secret: &[u8; 32]) -> String {
    format!("mark-{}", crate::nip98::hex(&secret[..4]))
}

/// The messenger of a device that believes `stand`, with relays that say
/// the same.
pub(crate) fn fake_pq(stand: Stand) -> FakePq {
    FakePq {
        local: Mutex::new(stand),
        relays: Mutex::new(Some(stand)),
        earlier: Mutex::default(),
        leak_before: Mutex::default(),
        look_fails: AtomicBool::new(false),
        held_fails: AtomicBool::new(false),
        fresh_errs: AtomicBool::new(false),
        no_copy: AtomicBool::new(false),
        unsettled: AtomicBool::new(false),
        looks: AtomicUsize::new(0),
        freshes: AtomicUsize::new(0),
        keyed: AtomicUsize::new(0),
        noted: Mutex::new(None),
    }
}

/// One device of the account: its data file, its messenger.
struct Device {
    _dir: tempfile::TempDir,
    db: Pool<Sqlite>,
    pq: FakePq,
}

impl Device {
    /// On the backend `cloud`, bound to nothing; the relays say what the
    /// device believes.
    async fn new(stand: Stand) -> Device {
        let dir = tempfile::tempdir().expect("dir");
        // The tables of a re-creation too, for the one test that runs one.
        let schemas = [veydan_core::SCHEMA, veydan_sync_host::SCHEMA, crate::recreate::SCHEMA];
        let db = veydan_core::db::open(&dir.path().join("app.db"), &schemas).await.expect("db");
        settings::set(&db, "sync_backend", config::CLOUD_BACKEND).await.expect("backend");
        Device { _dir: dir, db, pq: fake_pq(stand) }
    }

    fn sources(&self) -> Sources<'_> {
        Sources { db: &self.db, signer: &TestSigner, pq: Some(&self.pq) }
    }

    async fn bind(&self, vault_id: &str, vmk: &Vmk) {
        let binding = VaultBinding { vault_id: vault_id.to_string(), vmk_b64: vmk.to_base64() };
        config::save_binding(&self.db, &binding).await.expect("bound");
    }

    /// A create as `sync_create_vault` runs it: the module makes the
    /// manifest, the engine writes it into the empty root, the device is
    /// bound.
    async fn create(&self, root: &Path) -> (String, Vmk) {
        let make = new_vault(&self.sources()).await.expect("the maker");
        let device = config::device_id(&self.db).await.expect("device");
        let (engine, vmk) = Engine::create_with(Box::new(LocalDir::new(root)), &device, make)
            .await
            .expect("created");
        self.bind(engine.vault_id(), &vmk).await;
        (engine.vault_id().to_string(), vmk)
    }

    async fn settle(&self, root: &Path) -> VaultStatus {
        settle(&self.sources(), || Ok(Box::new(LocalDir::new(root)) as Box<dyn Storage>))
            .await
            .expect("settled")
    }

    /// The look the person asks for (`cloud_vault_status`).
    async fn settle_asked(&self, root: &Path) -> VaultStatus {
        settle_asked(&self.sources(), || Ok(Box::new(LocalDir::new(root)) as Box<dyn Storage>))
            .await
            .expect("settled")
    }

    /// A join as `join_with` runs it, up to the key: the manifest is read
    /// and the module is asked.
    async fn join(&self, root: &Path) -> CmdResult<Vmk> {
        self.join_asking(root, Ask::default()).await
    }

    async fn join_asking(&self, root: &Path, ask: Ask) -> CmdResult<Vmk> {
        let storage = LocalDir::new(root);
        let manifest = manifest_of(root).await;
        unlock(&self.sources(), &storage, &manifest, ask).await
    }
}

async fn manifest_of(root: &Path) -> Manifest {
    match Engine::probe(&LocalDir::new(root)).await.expect("probe") {
        Probe::Vault(manifest) => manifest,
        other => panic!("no vault: {other:?}"),
    }
}

/// Every object of a storage with its bytes.
fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).expect("dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let key = path.strip_prefix(root).expect("under the root").to_string_lossy().into_owned();
                out.insert(key, std::fs::read(&path).expect("read"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn opens_with(manifest: &Manifest, passphrase: &str) -> Option<[u8; 32]> {
    match manifest.unlock(passphrase) {
        Ok(vmk) => Some(vmk.0),
        Err(SyncError::WrongPassphrase) => None,
        Err(e) => panic!("{e}"),
    }
}

async fn origin_of(root: &Path, vault_id: &str, vmk: &Vmk) -> Option<Origin> {
    Engine::with_key(Box::new(LocalDir::new(root)), vmk, vault_id, "reader")
        .read_origin()
        .await
        .expect("origin")
}

fn word_of(e: &AppError) -> String {
    e.to_string()
}

fn key(generation: u32, key: [u8; 32]) -> VaultKey {
    VaultKey { generation, key: Zeroizing::new(key) }
}

fn exposed_in(origin: &Origin) -> Vec<&str> {
    origin.exposed.iter().map(|e| e.why.as_str()).collect()
}

/// `crates/recovery/golden/vault-origin-seal.json`: the bytes the seal is
/// made over are those `Origin::claim` writes, and the seal of this module
/// is the one of the golden file (C3).
#[test]
fn vault_origin_seal_vectors() {
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("../../recovery/golden/vault-origin-seal.json")).expect("golden");
    let hex32 = |text: &str| crate::social::unhex32(text).expect("32 bytes of hex");
    let k_pq = hex32(golden["k_pq_hex"].as_str().expect("k_pq"));
    let account = hex32(golden["inputs"]["npub_hex"].as_str().expect("npub"));
    let vectors = golden["vectors"].as_array().expect("vectors");
    assert_eq!(vectors.len(), 3);
    for v in vectors {
        let text = |name: &str| v[name].as_str().expect(name).to_string();
        let generation = v["generation"].as_u64().expect("generation") as u32;
        let mut origin = Origin::new(&text("kind"), 7, generation);
        origin.moves = v["moves"].as_u64().expect("moves") as u32;
        origin.lived = v["lived"].as_u64().expect("lived") as u32;
        origin.revision = v["revision"].as_u64().expect("revision") as u32;
        let ancestors: Vec<String> =
            v["ancestors"].as_array().expect("ancestors").iter().map(|a| a.as_str().expect("id").to_string()).collect();
        if let Some(nearest) = ancestors.first() {
            origin.from =
                Some(origin::From { vault_id: nearest.clone(), ancestors: ancestors.clone(), ..origin::From::default() });
        }
        for word in v["exposed"].as_array().expect("exposed") {
            origin.expose(word[0].as_str().expect("why"), word[1].as_u64().expect("at"));
        }
        // What is not in the claim changes no seal.
        origin.note("noted_beside", 9);
        let vault_id = text("vault_id");
        assert_eq!(crate::nip98::hex(&origin.claim(&vault_id).expect("claim")), text("claim_hex"));
        let holder = key(generation, k_pq);
        seal(&mut origin, &vault_id, &holder, &account).expect("sealed");
        let made = origin.seal.clone().expect("a seal");
        assert_eq!((made.generation, made.mac.as_str()), (generation, text("mac_hex").as_str()));
        let keys = VaultKeys { current: Some(key(generation, k_pq)), ..VaultKeys::default() };
        assert!(verified(&origin, &vault_id, &keys, Some(&account)));
        // Another vault, another account, a key of another generation, no
        // key at all, one more word: no seal.
        assert!(!verified(&origin, &"ee".repeat(16), &keys, Some(&account)));
        assert!(!verified(&origin, &vault_id, &keys, Some(&[9; 32])));
        let other = VaultKeys { current: Some(key(generation + 1, k_pq)), ..VaultKeys::default() };
        assert!(!verified(&origin, &vault_id, &other, Some(&account)));
        let earlier = VaultKeys { earlier: vec![key(generation, k_pq)], ..other };
        assert!(verified(&origin, &vault_id, &earlier, Some(&account)), "a key of an earlier generation checks its seal");
        assert!(!verified(&origin, &vault_id, &VaultKeys::default(), Some(&account)));
        let mut grown = origin.clone();
        grown.expose("one_more", 1);
        assert!(!verified(&grown, &vault_id, &keys, Some(&account)));
        let mut shrunk = origin.clone();
        if shrunk.exposed.pop().is_some() {
            assert!(!verified(&shrunk, &vault_id, &keys, Some(&account)));
        }
    }
}

/// The rule for an account without the protection (the top of vault.rs):
/// a device that holds no secret and knows no record joins, creates and
/// is looked at as before — the same passphrase, no relay asked by a join,
/// relays that are down stop nothing, and the vault is byte for byte what
/// it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_without_the_protection_goes_the_way_of_before() {
    let root = tempfile::tempdir().expect("root");
    // The vault as a build before this one made it.
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
        .await
        .expect("a vault of before");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let before = snapshot(root.path());

    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, None);
    device.pq.look_fails.store(true, Ordering::SeqCst);

    // A join: the passphrase of before opens, and the relays are asked
    // once, by a question that tells silence apart (fourth review, C3: the
    // messenger's look answers what is kept). Down, they say nothing: the
    // join of before goes on, marked, and nothing is written.
    let joined = device.join(root.path()).await.expect("joined on silence");
    assert_eq!(joined.0, vmk.0);
    assert_eq!(device.pq.asked(), (0, 1), "one question");
    assert_eq!(snapshot(root.path()), before);
    assert!(settings::get(&device.db, UNVERIFIED_KEY).await.is_some(), "asked again later");
    // They answer «no record»: the join of before, no mark.
    device.pq.look_fails.store(false, Ordering::SeqCst);
    device.pq.set(Stand::None, Some(Stand::None));
    let joined = device.join(root.path()).await.expect("joined");
    assert_eq!(joined.0, vmk.0);
    assert_eq!(device.pq.asked(), (0, 2), "one question a join");
    assert_eq!(settings::get(&device.db, REFUSED_KEY).await, None);
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None);
    device.pq.set(Stand::None, None);
    device.pq.look_fails.store(true, Ordering::SeqCst);

    // A create with the relays down: the manifest of before, under the
    // passphrase of before.
    let make = new_vault(&device.sources()).await.expect("relays that are down refuse nothing");
    let (manifest, made) = make().expect("made");
    assert_eq!(opens_with(&manifest, &v1()), Some(made.0));
    assert_eq!(device.pq.asked(), (1, 2), "a create asks once");
    assert_eq!(settings::get(&device.db, MADE_KEY).await, None);

    // Bound: the look reads the manifest (it is what tells a vault of
    // before from one a holder wrapped again, row 66 of the list), asks no
    // relay and writes nothing.
    device.bind(&vault_id, &vmk).await;
    let opened = AtomicUsize::new(0);
    let status = settle(&device.sources(), || {
        opened.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(LocalDir::new(root.path())) as Box<dyn Storage>)
    })
    .await
    .expect("settled");
    assert_eq!(opened.load(Ordering::SeqCst), 1, "the storage is opened once");
    assert_eq!(device.pq.asked(), (1, 2), "a look asks nothing more");
    assert_eq!(
        (status.storage.as_str(), status.vault.as_str(), status.opens, status.closed),
        ("cloud", "v1", true, false)
    );
    assert_eq!(status.exposed, [exposed::PASSPHRASE_V1]);
    assert_eq!(device.pq.note().vault, "v1");
    assert_eq!(settings::get(&device.db, ACCEPTED_KEY).await, None);
    assert_eq!(snapshot(root.path()), before, "an untouched vault of before is byte for byte what it was");
    // The one key derivation of the try is spent once per manifest.
    let facts = settings::get(&device.db, FACTS_KEY).await.expect("what the try found");
    assert_eq!(device.settle(root.path()).await, status);
    assert_eq!(settings::get(&device.db, FACTS_KEY).await, Some(facts));
    assert_eq!(device.pq.asked(), (1, 2));
    assert_eq!(snapshot(root.path()), before);

    // A product whose messenger keeps no secret at all: the same.
    let bare = Sources { db: &device.db, signer: &TestSigner, pq: None };
    let manifest = manifest_of(root.path()).await;
    let joined = unlock(&bare, &LocalDir::new(root.path()), &manifest, Ask::default()).await.expect("joined");
    assert_eq!(joined.0, vmk.0);
    let (manifest, made) = (new_vault(&bare).await.expect("maker"))().expect("made");
    assert_eq!(opens_with(&manifest, &v1()), Some(made.0));
    assert_eq!(snapshot(root.path()), before);
}

/// A vault made by a holder is under the passphrase v2 from its first
/// byte, in the frozen manifest; the nsec alone does not open it, and a
/// device that has only the nsec is told why and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_vault_does_not_open_with_the_nsec_alone() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    let status = a.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.closed, status.generation), ("v2", true, 1));
    assert!(status.exposed.is_empty() && status.since > 0);
    let origin = origin_of(root.path(), &vault_id, &vmk).await.expect("an origin");
    assert_eq!((origin.kind.as_str(), origin.generation), (origin::kind::BORN, 1));
    assert_eq!(settings::get(&a.db, MADE_KEY).await, None);

    // The manifest is the frozen one (spec 9.5): its four fields, version 1.
    let bytes = std::fs::read(root.path().join("manifest.json")).expect("manifest");
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    let fields: Vec<&str> = json.as_object().expect("object").keys().map(String::as_str).collect();
    assert_eq!(fields, ["kdf", "vault_id", "version", "wrapped_vmk"]);
    assert_eq!(json["version"], 1);
    let manifest = Manifest::from_json(&bytes).expect("the reader of before reads it");
    assert_eq!(opens_with(&manifest, &v2(&K1, 1, &vault_id)), Some(vmk.0));
    assert_eq!(opens_with(&manifest, &v1()), None, "the nsec alone does not open it");

    let before = snapshot(root.path());
    // The same nsec, nothing of the secret; the relays know the record.
    let b = Device::new(Stand::None).await;
    b.pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
    let refused = b.join(root.path()).await.err().expect("refused");
    assert!(word_of(&refused).starts_with(words::NEEDS_CONFIRM), "{refused}");
    assert_eq!(b.pq.asked(), (1, 0), "asked once every passphrase failed");
    assert!(config::load_binding(&b.db).await.is_none());
    let status = b.settle(root.path()).await;
    assert_eq!(
        (status.storage.as_str(), status.vault.as_str(), status.opens, status.why_not.as_deref()),
        ("cloud", "unknown", false, Some("needs_confirm"))
    );
    // Bound to nothing, it cannot know that no device of the account syncs
    // into a vault under the passphrase of before (seventh review, S4).
    assert_eq!(b.pq.note().vault, "unknown");

    // Nothing says the account has a secret: the word of before.
    let c = Device::new(Stand::None).await;
    c.pq.set(Stand::None, None);
    let refused = c.join(root.path()).await.err().expect("refused");
    assert_eq!(word_of(&refused), AppError::other(SyncError::WrongPassphrase).to_string());

    // A holder of another secret, after a reset made without the key of
    // the vault.
    let d = Device::new(Stand::Secret(2, K2)).await;
    let refused = d.join(root.path()).await.err().expect("refused");
    assert!(word_of(&refused).starts_with(words::OTHER_SECRET), "{refused}");

    assert_eq!(snapshot(root.path()), before, "a join that is refused writes nothing");
}

/// 14.4: no vault is made while a record of the account is known and the
/// secret is not here, even over an empty root; and nobody makes one over
/// a root that holds a catalogue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_without_the_secret_never_creates_a_vault() {
    // The device knows of the record.
    let known = Device::new(Stand::Unconfirmed(1)).await;
    let refused = new_vault(&known.sources()).await.err().expect("refused");
    assert!(word_of(&refused).starts_with(words::NEEDS_CONFIRM), "{refused}");
    assert_eq!(known.pq.asked(), (0, 0));

    // It does not yet; the relays do.
    let fresh = Device::new(Stand::None).await;
    fresh.pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
    let refused = new_vault(&fresh.sources()).await.err().expect("refused");
    assert!(word_of(&refused).starts_with(words::NEEDS_CONFIRM), "{refused}");
    assert_eq!(fresh.pq.asked(), (1, 0));
    assert_eq!(settings::get(&fresh.db, MADE_KEY).await, None);

    // A root with a catalogue is not empty: the engine refuses a holder too.
    let root = tempfile::tempdir().expect("root");
    let catalogue = root.path().join(catalogue_of(&"ab".repeat(16)));
    std::fs::create_dir_all(&catalogue).expect("catalogue");
    std::fs::write(catalogue.join("manifest.json"), b"{}").expect("manifest");
    let before = snapshot(root.path());
    let holder = Device::new(Stand::Secret(1, K1)).await;
    let make = new_vault(&holder.sources()).await.expect("maker");
    let made = Engine::create_with(Box::new(LocalDir::new(root.path())), "device", make).await;
    assert!(matches!(made, Err(SyncError::ForeignStorage)), "{:?}", made.err());
    assert_eq!(snapshot(root.path()), before);
}

/// The rule of 14.2 after a reset: the holder of the new secret that has
/// the key of the vault wraps the manifest under the new generation, once
/// the relays answered that it is the holder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_holder_rewraps_after_a_reset() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    a.settle(root.path()).await;

    // The reset is made; no relay answers yet: nothing is wrapped on the
    // strength of what the device believes.
    a.pq.set(Stand::Secret(2, K2), None);
    let before = snapshot(root.path());
    let status = a.settle(root.path()).await;
    assert_eq!(snapshot(root.path()), before);
    assert_eq!((status.vault.as_str(), status.generation), ("v2", 1));

    // The relays answer.
    a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let status = a.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.closed, status.generation), ("v2", true, 2));
    let manifest = manifest_of(root.path()).await;
    assert_eq!(opens_with(&manifest, &v2(&K2, 2, &vault_id)), Some(vmk.0), "the same key, the new wrap");
    assert_eq!(opens_with(&manifest, &v2(&K1, 1, &vault_id)), None);
    let origin = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!((origin.kind.as_str(), origin.generation), (origin::kind::BORN, 2));
    // Only the manifest and the origin changed.
    let after = snapshot(root.path());
    let changed: Vec<&String> = after.iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|(k, _)| k).collect();
    assert_eq!(changed, ["manifest.json", "origin.bin"]);
    assert_eq!(after.len(), before.len());

    // A device that joins with the new secret opens it; one whose secret
    // is newer still and that keeps this one as an earlier generation
    // (decision D21) opens it too.
    let b = Device::new(Stand::Secret(2, K2)).await;
    assert_eq!(b.join(root.path()).await.expect("joined").0, vmk.0);
    let later = Device::new(Stand::Secret(3, KX)).await;
    *later.pq.earlier.lock().unwrap() = vec![(2, K2)];
    assert_eq!(later.join(root.path()).await.expect("joined by the earlier secret").0, vmk.0);
    assert_eq!(snapshot(root.path()), after);
}

/// The rule of 14.2 for a device confirmed later, over a vault of before
/// (decision Р1): to be confirmed it reads and never wraps; a holder, it
/// wraps at once, and the origin says the key once lay under the
/// passphrase of the nsec.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_holder_rewraps_after_being_confirmed() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
        .await
        .expect("a vault of before");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let before = snapshot(root.path());

    // The protection was turned on elsewhere: this device has the key of
    // the vault and is to be confirmed.
    let device = Device::new(Stand::Unconfirmed(1)).await;
    device.bind(&vault_id, &vmk).await;
    let status = device.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.opens, status.closed), ("v1", true, false));
    assert_eq!(status.exposed, [exposed::PASSPHRASE_V1]);
    assert_eq!(snapshot(root.path()), before, "a device to be confirmed never wraps");
    assert!(opens_by_nsec(&device.db).await, "the key of a vault of before may go in a NIP-44 blob");

    // Confirmed.
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    let status = device.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.opens, status.closed, status.generation), ("rewrapped", true, false, 1));
    assert_eq!(status.exposed, [exposed::REWRAPPED_ONLY]);
    assert!(status.since > 0);
    let manifest = manifest_of(root.path()).await;
    assert_eq!(opens_with(&manifest, &v1()), None, "the wrap of the nsec left the server");
    assert_eq!(opens_with(&manifest, &v2(&K1, 1, &vault_id)), Some(vmk.0));
    let origin = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(origin.kind, origin::kind::REWRAPPED);
    assert!(!opens_by_nsec(&device.db).await);
    assert_eq!(
        device.pq.note(),
        VaultNote { vault: "rewrapped".into(), closed: false, exposed: vec![exposed::REWRAPPED_ONLY.into()], bound: true, moved_at: 0 }
    );

    // Nothing more to do, here or on a device confirmed after the wrap is
    // of its generation.
    let after = snapshot(root.path());
    device.settle(root.path()).await;
    let other = Device::new(Stand::Secret(1, K1)).await;
    other.bind(&vault_id, &vmk).await;
    let status = other.settle(root.path()).await;
    assert_eq!(status.vault, "rewrapped");
    assert_eq!(snapshot(root.path()), after);
}

/// Round 2 of pq/enable, 3. The protection turned on by itself on the
/// only device of an account that has no twelve words: the secret lives
/// on this device alone, and a manifest wrapped under it is lost with the
/// device. The manifest stays under the passphrase of before, which the
/// status says, until a copy of the secret lives outside the device — the
/// escrow of the twelve words that names this vault carries it, a key
/// backup was issued, or another device of the vault says in its card
/// that it holds it. Each of the three lets the wrap go; nothing else
/// does. Round 3: «it» is the secret of this device by its key, where
/// the escrow or the card names the key — a secret another device made
/// under the same generation is no copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vault_of_before_is_wrapped_under_the_secret_only_once_a_copy_of_it_exists() {
    for copy in [
        "escrow",
        "backup",
        "device",
        "device of before",
        "device that wrote lately",
        "device a little ahead",
        "device dated ahead that wrote lately",
    ] {
        let root = tempfile::tempdir().expect("root");
        let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
            .await
            .expect("a vault of before");
        let vault_id = engine.vault_id().to_string();
        drop(engine);
        let before = snapshot(root.path());
        let device = Device::new(Stand::Secret(1, K1)).await;
        device.pq.no_copy.store(true, Ordering::SeqCst);
        device.bind(&vault_id, &vmk).await;

        // A holder, ready, the relays answer: and no copy anywhere.
        let status = device.settle(root.path()).await;
        assert_eq!((status.vault.as_str(), status.opens, status.rewrap_waits_copy), ("v1", true, true), "{copy}");
        assert_eq!(snapshot(root.path()), before, "nothing was written: the nsec alone still opens the vault");
        // What is no copy of this secret in this vault.
        note_escrow_secret(&device.db, &vault_id, 0, None).await;
        note_escrow_secret(&device.db, &"ee".repeat(16), 1, Some(mark_of(&K1))).await;
        // Written a day ago, as the card of a device that lives is.
        let lately = now() - 24 * 3600;
        let listed_at = |own: bool,
                         generation: Option<u32>,
                         forgotten: bool,
                         held_fp: Option<String>,
                         card_at: Option<u64>,
                         last_write_at: Option<u64>| {
            serde_json::json!([{
                "id": "d", "name": "d", "own": own, "generation": generation, "forgotten": forgotten, "held_fp": held_fp,
                "card_at": card_at, "last_write_at": last_write_at,
            }])
            .to_string()
        };
        let listed =
            |own: bool, generation: Option<u32>, forgotten: bool, held_fp: Option<String>| {
                listed_at(own, generation, forgotten, held_fp, Some(lately), None)
            };
        // Round 4, D2: 31 days ago, by the card and by the storage.
        let long_ago = now() - 31 * 24 * 3600;
        // Round 5, R5-4: a year ahead of the clock of this device.
        let far_ahead = now() + 365 * 24 * 3600;
        // Round 3: a secret of the same generation that gives another key
        // — the other device made one at the same moment, and one of the
        // two yields — is no copy of this one, in a card or in the escrow.
        let other_key = Some(mark_of(&K2));
        for no_copy in [
            listed(true, Some(1), false, Some(mark_of(&K1))),
            listed(false, None, false, None),
            listed(false, Some(1), true, Some(mark_of(&K1))),
            listed(false, Some(1), false, other_key.clone()),
            // Round 4, D2: the card of a device nobody saw write for more
            // than 30 days — a phone that was lost — is no copy, whatever
            // it says it holds; nor is a card without any date.
            listed_at(
                false,
                Some(1),
                false,
                Some(mark_of(&K1)),
                Some(long_ago),
                None,
            ),
            listed_at(
                false,
                Some(1),
                false,
                Some(mark_of(&K1)),
                Some(long_ago),
                Some(long_ago),
            ),
            listed_at(false, Some(1), false, Some(mark_of(&K1)), None, None),
            // Round 5, R5-4: a date ahead of the clock by more than ten
            // minutes is no date — the card of a lost phone whose clock
            // stood a year ahead would be «written lately» for a year —
            // whether it is the card's or the one of its last write, and
            // an old date beside it is as old as it was.
            listed_at(
                false,
                Some(1),
                false,
                Some(mark_of(&K1)),
                Some(far_ahead),
                None,
            ),
            listed_at(
                false,
                Some(1),
                false,
                Some(mark_of(&K1)),
                Some(far_ahead),
                Some(long_ago),
            ),
            listed_at(
                false,
                Some(1),
                false,
                Some(mark_of(&K1)),
                Some(long_ago),
                Some(far_ahead),
            ),
        ] {
            settings::set(&device.db, "sync_devices", &no_copy).await.expect("list");
            assert!(device.settle(root.path()).await.rewrap_waits_copy, "{copy}: {no_copy}");
        }
        note_escrow_secret(&device.db, &vault_id, 1, other_key).await;
        assert!(device.settle(root.path()).await.rewrap_waits_copy, "{copy}: an escrow that carries the other secret");
        assert_eq!(snapshot(root.path()), before);

        match copy {
            "escrow" => note_escrow_secret(&device.db, &vault_id, 1, Some(mark_of(&K1))).await,
            "backup" => device.pq.no_copy.store(false, Ordering::SeqCst),
            // A card of a build before `held_fp` tells by its generation.
            "device of before" => settings::set(&device.db, "sync_devices", &listed(false, Some(1), false, None)).await.expect("list"),
            // An old date in its card (its clock, or a card not written
            // again yet) and a write the storage dates lately.
            "device that wrote lately" => {
                let list = listed_at(
                    false,
                    Some(1),
                    false,
                    Some(mark_of(&K1)),
                    Some(long_ago),
                    Some(lately),
                );
                settings::set(&device.db, "sync_devices", &list)
                    .await
                    .expect("list")
            }
            // Round 5, R5-4: the clocks of two devices differ by minutes;
            // a card dated five minutes ahead is one written now.
            "device a little ahead" => {
                let list = listed_at(
                    false,
                    Some(1),
                    false,
                    Some(mark_of(&K1)),
                    Some(now() + 5 * 60),
                    None,
                );
                settings::set(&device.db, "sync_devices", &list)
                    .await
                    .expect("list")
            }
            // A date ahead in its card is no date, and the write the
            // storage dates lately counts all the same.
            "device dated ahead that wrote lately" => {
                let list = listed_at(
                    false,
                    Some(1),
                    false,
                    Some(mark_of(&K1)),
                    Some(far_ahead),
                    Some(lately),
                );
                settings::set(&device.db, "sync_devices", &list)
                    .await
                    .expect("list")
            }
            _ => settings::set(&device.db, "sync_devices", &listed(false, Some(1), false, Some(mark_of(&K1)))).await.expect("list"),
        }
        let status = device.settle(root.path()).await;
        assert_eq!((status.vault.as_str(), status.rewrap_waits_copy, status.generation), ("rewrapped", false, 1), "{copy}");
        let manifest = manifest_of(root.path()).await;
        assert_eq!(opens_with(&manifest, &v1()), None, "{copy}");
        assert_eq!(opens_with(&manifest, &v2(&K1, 1, &vault_id)), Some(vmk.0), "{copy}");
    }
}

/// Round 2 of pq/enable, 4. A device whose record has not come back from
/// the relays — the account has not settled on its secret — wraps and
/// seals nothing with it: of two devices that made a secret each one
/// yields, and a manifest under its key would open for nobody else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_whose_record_has_not_come_back_wraps_nothing() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
        .await
        .expect("a vault of before");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let before = snapshot(root.path());
    let device = Device::new(Stand::Secret(1, K1)).await;
    device.pq.unsettled.store(true, Ordering::SeqCst);
    device.bind(&vault_id, &vmk).await;
    let status = device.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.opens), ("v1", true));
    assert_eq!(snapshot(root.path()), before, "nothing is wrapped with a secret that may yet yield");

    device.pq.unsettled.store(false, Ordering::SeqCst);
    forget_fresh(&device.db).await;
    assert_eq!(device.settle(root.path()).await.vault, "rewrapped");
}

/// Round 2 of pq/enable, 5. A generation names no one key. What a look
/// kept of a manifest is of the key held then: after the secret of the
/// device is replaced by another of the same generation the manifest is
/// tried again. And the origin sealed by the key this device made before
/// it took the one that stands still checks — that key is among its
/// earlier ones — and is sealed again by the key held now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_of_the_secret_inside_one_generation_is_seen_by_the_vault() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    a.settle(root.path()).await;
    let sealed = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    let (account, held, made) = (npub(), key(1, K1), key(1, KX));
    // The device that made KX took K1: K1 is held, KX is an earlier one
    // of the same generation. The seal of K1 checks; so does one of KX.
    let now = VaultKeys { current: Some(key(1, K1)), earlier: vec![key(1, KX)], leak_before: None };
    assert!(verified(&sealed, &vault_id, &now, Some(&account)));
    let mut by_made = sealed.clone();
    seal(&mut by_made, &vault_id, &made, &account).expect("sealed");
    assert!(verified(&by_made, &vault_id, &now, Some(&account)), "sealed by the key of before, of the same generation");
    assert!(!verified(&by_made, &vault_id, &VaultKeys { current: Some(held), ..VaultKeys::default() }, Some(&account)));

    // The other device made KX, and looked at the vault with it: nothing
    // of its keys opens the manifest.
    let b = Device::new(Stand::Secret(1, KX)).await;
    b.pq.set(Stand::Secret(1, KX), Some(Stand::Unconfirmed(1)));
    b.bind(&vault_id, &vmk).await;
    b.settle(root.path()).await;
    let facts: Facts = settings::get_json(&b.db, FACTS_KEY).await.expect("facts");
    assert_eq!((facts.by, facts.generation), (By::None, 1));
    // It takes K1, the secret that stands, under the same generation: the
    // same manifest is tried again, and opens.
    b.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    *b.pq.earlier.lock().unwrap() = vec![(1, KX)];
    let before = snapshot(root.path());
    let status = b.settle(root.path()).await;
    let facts: Facts = settings::get_json(&b.db, FACTS_KEY).await.expect("facts");
    assert_eq!((facts.by, facts.generation), (By::V2, 1), "tried again with the key held now");
    assert!(status.closed, "{status:?}");
    assert_eq!(snapshot(root.path()), before, "the manifest opened as it lay: nothing was wrapped again on what the key of before did not open");
}

/// The sync settings warn of a vault of a protected account that is not
/// closed — under the passphrase of before, wrapped again only, or with
/// another way to its key — now that the marks of the chats no longer do
/// (the owner's word, 2026-12-06). Never for an account without the
/// protection, a device bound to nothing, a closed vault, or a storage of
/// the user's own with no other way to its key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vault_that_is_not_closed_is_warned_of_in_the_settings() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
        .await
        .expect("a vault of before");
    let vault_id = engine.vault_id().to_string();
    drop(engine);

    // Without the protection a vault of before is the vault of the account.
    let plain = Device::new(Stand::None).await;
    plain.pq.set(Stand::None, Some(Stand::None));
    plain.bind(&vault_id, &vmk).await;
    assert_eq!(plain.settle(root.path()).await.warning, None);
    // Protected, to be confirmed: the vault of before is warned of.
    let device = Device::new(Stand::Unconfirmed(1)).await;
    device.bind(&vault_id, &vmk).await;
    let status = device.settle(root.path()).await;
    assert_eq!(status.vault, "v1");
    assert_eq!(status.warning.as_deref(), Some(warning::VAULT_V1));
    // It holds no secret and can make nothing anew: confirmed first
    // (eleventh review, 3).
    assert_eq!(status.remedy.as_deref(), Some(remedy::CONFIRM_DEVICE));
    // Confirmed, the holder wraps it again: still to be made anew.
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    let status = device.settle(root.path()).await;
    assert_eq!(status.vault, "rewrapped");
    assert_eq!(status.warning.as_deref(), Some(warning::VAULT_REWRAPPED));
    assert_eq!(status.remedy.as_deref(), Some(remedy::RECREATE));
    assert_eq!(kept_status(&device.db).await.and_then(|s| s.warning).as_deref(), Some(warning::VAULT_REWRAPPED));
    // The account has trusted people, and `exposed` does not say so yet:
    // the escrow would name the vault made anew at once, and their shares
    // expose it again — made anew twice (fifteenth review, L1-1). A device
    // without the words cannot tell and cannot issue them: it is told to
    // issue them where they are kept (row 230 of §11).
    note_trusted(&device.db, Some(true)).await;
    assert_eq!(device.settle(root.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    // With the words, shares out: issued anew first; none out: made anew.
    note_words(&device.db, Some(WORDS)).await;
    note_shares(&device.db, WORDS, true).await;
    assert_eq!(device.settle(root.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));
    note_shares(&device.db, WORDS, false).await;
    assert_eq!(device.settle(root.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    // Shares of the words out, trusted people not known: issued anew first.
    note_trusted(&device.db, Some(false)).await;
    note_shares(&device.db, WORDS, true).await;
    assert_eq!(device.settle(root.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));
    // The account let go: what was noted of it goes, the trusted people
    // too.
    note_trusted(&device.db, Some(true)).await;
    forget_shares(&device.db).await;
    assert_eq!(device.settle(root.path()).await.remedy.as_deref(), Some(remedy::RECREATE));

    // A vault of the second kind: closed, then with shares of the twelve
    // words out.
    let closed = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (v2_id, v2_vmk) = a.create(closed.path()).await;
    assert_eq!(a.settle(closed.path()).await.warning, None);
    // A device to be confirmed has no key of the passphrase v2 (the
    // messenger gives it none): it cannot tell the vault closed, and is
    // not warned of what it cannot prove (tenth review, 1).
    let waiting = Device::new(Stand::Unconfirmed(1)).await;
    waiting.bind(&v2_id, &v2_vmk).await;
    let status = waiting.settle(closed.path()).await;
    assert!(!status.closed, "{status:?}");
    assert_eq!((status.warning, status.remedy), (None, None));
    // A holder the relays do not answer for opens it by a key of before:
    // not closed, nothing exposed, and nothing the person does lifts it
    // sooner than the holder's next look (eleventh review, 4).
    let behind = Device::new(Stand::Secret(2, K2)).await;
    *behind.pq.earlier.lock().unwrap() = vec![(1, K1)];
    behind.pq.set(Stand::Secret(2, K2), None);
    behind.bind(&v2_id, &v2_vmk).await;
    let status = behind.settle(closed.path()).await;
    assert!(!status.closed && status.exposed.is_empty(), "{status:?}");
    assert_eq!((status.warning, status.remedy), (None, None));
    note_exposed(&a.db, &v2_id, exposed::ESCROW_SHARES).await;
    let status = a.settle(closed.path()).await;
    assert_eq!(status.warning.as_deref(), Some(warning::VAULT_EXPOSED));
    // A device that keeps no words cannot tell whether shares are out:
    // new words here would void those the keeper may have just written
    // down, so nothing is offered here (twelfth review, 3) — the person is
    // told to issue them on the device that keeps them (row 230 of §11).
    assert_eq!(status.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    // Shares out: the words are issued anew first (tenth review, 2).
    note_shares(&a.db, WORDS, true).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));
    // Issued anew with no share out: the vault is made anew next, and the
    // warning does not stay with words nobody can follow (eleventh review,
    // 2).
    note_shares(&a.db, WORDS, false).await;
    let status = a.settle(closed.path()).await;
    assert_eq!(status.warning.as_deref(), Some(warning::VAULT_EXPOSED));
    assert_eq!(status.remedy.as_deref(), Some(remedy::RECREATE));
    // What was noted of other words is not read: the words in force here
    // changed (a restore by others, another identity; twelfth review, 2).
    note_words(&a.db, Some("other words")).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    note_words(&a.db, Some(WORDS)).await;
    // The start refuses on a device the relays do not name the holder
    // now: not offered then (twelfth review, 4).
    a.pq.set(Stand::Secret(1, K1), None);
    forget_fresh(&a.db).await;
    assert_eq!(a.settle(closed.path()).await.remedy, None);
    // Relays that did not answer are not asked by every look within the
    // hour, each one a wait under the lane (thirteenth review, B).
    let asked = a.pq.asked().1;
    assert_eq!(a.settle(closed.path()).await.remedy, None);
    assert_eq!(a.pq.asked().1, asked, "not asked again within the hour");
    // The relays answer again: the silence is asked again an hour later,
    // or at once when the standing changes (the messenger tells it).
    a.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    assert_eq!(a.settle(closed.path()).await.remedy, None);
    // The look the person asks for asks them again at once (fifteenth
    // review, L4-1): the silence is kept for the looks that come by
    // themselves only.
    assert_eq!(a.settle_asked(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    a.pq.set(Stand::Secret(1, K1), None);
    forget_fresh(&a.db).await;
    assert_eq!(a.settle(closed.path()).await.remedy, None);
    a.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    forget_fresh(&a.db).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    // The account let go on this device: what was noted of its words goes.
    forget_shares(&a.db).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    // The silence of the relays goes with the account: the one made next
    // on this device is asked at once, not an hour later (fourteenth
    // review, 4).
    note_words(&a.db, Some(WORDS)).await;
    note_shares(&a.db, WORDS, false).await;
    a.pq.set(Stand::Secret(1, K1), None);
    forget_fresh(&a.db).await;
    assert_eq!(a.settle(closed.path()).await.remedy, None);
    forget_shares(&a.db).await;
    note_words(&a.db, Some(WORDS)).await;
    note_shares(&a.db, WORDS, false).await;
    a.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    forget_shares(&a.db).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));

    // Bound to nothing: nothing to warn of here.
    let nothing = tempfile::tempdir().expect("root");
    let unbound = Device::new(Stand::Secret(1, K1)).await;
    assert_eq!(unbound.settle(nothing.path()).await.warning, None);
    // A storage of the user's own: only another way to its key.
    let own = Device::new(Stand::Secret(1, K1)).await;
    settings::set(&own.db, "sync_backend", "folder").await.expect("backend");
    own.bind(&"0a".repeat(16), &Vmk([7; 32])).await;
    assert_eq!(own.settle(nothing.path()).await.warning, None);
    note_exposed(&own.db, &"0a".repeat(16), exposed::ESCROW_SHARES).await;
    let status = own.settle(nothing.path()).await;
    assert_eq!(status.warning.as_deref(), Some(warning::VAULT_EXPOSED));
    assert_eq!(status.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    note_shares(&own.db, WORDS, true).await;
    assert_eq!(own.settle(nothing.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));
    // No share out any more: a storage of the user's own is never made
    // anew, so nothing is offered.
    note_shares(&own.db, WORDS, false).await;
    assert_eq!(own.settle(nothing.path()).await.remedy, None);
}

/// The address of the twelve words of the tests.
const WORDS: &str = "the address of the words";

/// A device whose box keeps the words in force and that noted nothing of
/// their shares — updated from a build before the count of the shares,
/// whose escrow was not written or looked at since — works them out from
/// its box at the look: words of an older build are taken as shared, and
/// the remedy says to issue new words, where it said nothing at all (row
/// 230 of §11 of internal/pq-plan.md). What an escrow, a reissue or a
/// restore noted stays; a box without words notes none; a closed box
/// leaves what was noted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_look_takes_the_shares_of_the_words_from_the_box() {
    let closed = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, _) = a.create(closed.path()).await;
    note_exposed(&a.db, &vault_id, exposed::ESCROW_SHARES).await;
    let boxed = crate::fake::MemoryBox::default();
    let rk = veydan_recovery::RecoveryKey::generate().expect("rk");
    let address = crate::escrow::address_of_key(&rk).expect("address");
    crate::escrow::save_rk(&boxed, &rk, 1).await.expect("the words in the box");

    // Words of a build before the count: no mark of their shares.
    assert_eq!(crate::escrow::shares_of(&boxed, &address).await.expect("shares"), crate::escrow::Shares::Unknown);
    assert_eq!(shares_out(&a.db).await, None);
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    note_words_of(&a.db, &boxed).await;
    assert_eq!(shares_out(&a.db).await, Some(true), "taken as shared");
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));

    // What the escrow noted of these words stays: the box does not
    // overrule it at the next look.
    note_shares(&a.db, &address, false).await;
    note_words_of(&a.db, &boxed).await;
    assert_eq!(shares_out(&a.db).await, Some(false));
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));

    // Other words in the box now (a restore, a reissue elsewhere): what
    // was noted of the words before is not read, and these, made by a
    // build that keeps count with no share out, are made anew next.
    let fresh = crate::fake::MemoryBox::default();
    let new = veydan_recovery::RecoveryKey::generate().expect("rk");
    let new_address = crate::escrow::address_of_key(&new).expect("address");
    crate::escrow::save_rk(&fresh, &new, 2).await.expect("the words in the box");
    crate::escrow::mark_shares(&fresh, &new_address, false).await.expect("no share out");
    note_words_of(&a.db, &fresh).await;
    assert_eq!(shares_out(&a.db).await, Some(false));
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    // Words whose shares went out, as the marks of the box say: issued
    // anew first.
    let shared = crate::fake::MemoryBox::default();
    let other = veydan_recovery::RecoveryKey::generate().expect("rk");
    crate::escrow::save_rk(&shared, &other, 3).await.expect("the words in the box");
    let other_address = crate::escrow::address_of_key(&other).expect("address");
    crate::escrow::mark_shares(&shared, &other_address, true).await.expect("shares out");
    note_words_of(&a.db, &shared).await;
    assert_eq!(shares_out(&a.db).await, Some(true));
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));

    // A closed box leaves what was noted; a box without words notes none.
    shared.close();
    note_words_of(&a.db, &shared).await;
    assert_eq!(shares_out(&a.db).await, Some(true));
    let empty = crate::fake::MemoryBox::default();
    note_words_of(&a.db, &empty).await;
    assert_eq!(shares_out(&a.db).await, None);
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
}

/// QA of rc.3, 2026-12-11: the words issued on a phone, a computer brought
/// the account by a link, a vault with the kinds of the browser that only
/// Space on a computer makes anew — the phone sent the person to the
/// computer, the computer to the device that keeps the words. The keeper
/// notes for its card whether shares of its words are out; a device that
/// keeps no words reads the cards of the others (`words_shared_elsewhere`)
/// and is offered the re-creation where they say none went out, as the
/// keeper would be, trusted people or not. A card that says «out», or no
/// card that says anything: it cannot tell, as before (twelfth review, 3).
/// Words this
/// device learnt were replaced on another one are not in force: nothing is
/// noted of them, for the remedy or for the card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_without_the_words_reads_their_shares_in_the_card_of_their_keeper() {
    let closed = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, _) = a.create(closed.path()).await;
    note_exposed(&a.db, &vault_id, exposed::ESCROW_SHARES).await;
    let card = || settings::get_json::<bool>(&a.db, veydan_sync_host::devices::WORDS_SHARED_KEY);

    // The keeper: what it noted of its words goes into its card.
    note_words(&a.db, Some(WORDS)).await;
    note_shares(&a.db, WORDS, false).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    assert_eq!(card().await, Some(false));
    note_shares(&a.db, WORDS, true).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS));
    assert_eq!(card().await, Some(true));

    // The computer keeps no words: it tells nothing of them, and reads the
    // card of the phone.
    forget_shares(&a.db).await;
    let db = &a.db;
    let phone = |shared: Option<bool>| async move {
        let list = serde_json::json!([
            {"id": "phone", "name": "phone", "own": false, "key": "confirmed", "card_at": now(), "words_shared": shared},
            {"id": "own", "name": "", "own": true},
        ]);
        settings::set_json(db, "sync_devices", &list).await.expect("the list");
    };
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    assert_eq!(card().await, None, "no words kept here, nothing told");
    phone(Some(false)).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    assert_eq!(card().await, None, "what another device said is not this one's word");
    phone(Some(true)).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    phone(None).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    // The account has trusted people: the keeper, which knows its shares
    // best, makes the vault anew all the same, and so does this device.
    phone(Some(false)).await;
    note_trusted(&a.db, Some(true)).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    note_trusted(&a.db, Some(false)).await;
    // An id this install wrote under before is no other device.
    let list = serde_json::json!([{"id": "before", "name": "", "own": false, "former_own": true, "key": "confirmed", "card_at": now(), "words_shared": false}]);
    settings::set_json(db, "sync_devices", &list).await.expect("the list");
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    // The account let go here: the card says nothing of the words any more.
    note_words(db, Some(WORDS)).await;
    note_shares(db, WORDS, false).await;
    a.settle(closed.path()).await;
    assert_eq!(card().await, Some(false));
    forget_shares(db).await;
    assert_eq!(card().await, None);

    // Words in the box of this device, replaced since on another one: not
    // in force — the card of the keeper decides, and this card says nothing.
    phone(None).await;
    let boxed = crate::fake::MemoryBox::default();
    let rk = veydan_recovery::RecoveryKey::generate().expect("rk");
    let address = crate::escrow::address_of_key(&rk).expect("address");
    crate::escrow::save_rk(&boxed, &rk, 1).await.expect("the words in the box");
    crate::escrow::mark_shares(&boxed, &address, false).await.expect("no share out");
    let state = serde_json::json!({"address": address, "fingerprint": "f", "generation": 1, "written_at": 1});
    let state: crate::escrow::EscrowState = serde_json::from_value(state).expect("a state");
    crate::escrow::save_state(&boxed, &state).await.expect("the state");
    note_words_of(&a.db, &boxed).await;
    assert_eq!(shares_out(&a.db).await, Some(false));
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    assert_eq!(card().await, Some(false));
    // A state of other words that says «replaced» says nothing of these (a
    // look in the middle of a reissue here).
    let other = serde_json::json!({"address": "other words", "fingerprint": "f", "generation": 1, "written_at": 1, "replaced_at": 5});
    let other: crate::escrow::EscrowState = serde_json::from_value(other).expect("a state");
    crate::escrow::save_state(&boxed, &other).await.expect("the state");
    note_words_of(&a.db, &boxed).await;
    assert_eq!(shares_out(&a.db).await, Some(false));
    crate::escrow::save_state(&boxed, &state).await.expect("the state");
    crate::escrow::mark_replaced(&boxed).await.expect("replaced");
    note_words_of(&a.db, &boxed).await;
    assert_eq!(shares_out(&a.db).await, None);
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    assert_eq!(card().await, None);
    // What an escrow pass or a course notes of them again does not bring
    // them back.
    note_shares(db, &address, false).await;
    assert_eq!(shares_out(&a.db).await, None);
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::REISSUE_WORDS_ELSEWHERE));
    assert_eq!(card().await, None);
    phone(Some(false)).await;
    assert_eq!(a.settle(closed.path()).await.remedy.as_deref(), Some(remedy::RECREATE));
    // Other words in the box (a restore): in force again.
    let fresh = crate::fake::MemoryBox::default();
    let new = veydan_recovery::RecoveryKey::generate().expect("rk");
    let new_address = crate::escrow::address_of_key(&new).expect("address");
    crate::escrow::save_rk(&fresh, &new, 2).await.expect("the words in the box");
    crate::escrow::mark_shares(&fresh, &new_address, false).await.expect("no share out");
    note_words_of(&a.db, &fresh).await;
    assert_eq!(shares_out(&a.db).await, Some(false));
    a.settle(closed.path()).await;
    assert_eq!(card().await, Some(false));
}

/// Two secrets under one generation: the record agrees with one of them.
/// The device with the other is not the holder once the relays answer —
/// it leaves the manifest, works on with the key of the vault it has, and
/// without that key is led to be confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_secret_of_one_generation_leaves_the_manifest() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    a.settle(root.path()).await;
    let before = snapshot(root.path());

    let second = Device::new(Stand::Secret(1, KX)).await;
    second.pq.set(Stand::Secret(1, KX), Some(Stand::Unconfirmed(1)));
    second.bind(&vault_id, &vmk).await;
    let status = second.settle(root.path()).await;
    assert_eq!(snapshot(root.path()), before, "the manifest is left");
    assert_eq!(second.pq.asked(), (0, 1), "the relays were asked before a wrap");
    assert!(status.opens);
    assert_eq!(opens_with(&manifest_of(root.path()).await, &v2(&K1, 1, &vault_id)), Some(vmk.0));

    let keyless = Device::new(Stand::Secret(1, KX)).await;
    keyless.pq.set(Stand::Secret(1, KX), Some(Stand::Unconfirmed(1)));
    let refused = keyless.join(root.path()).await.err().expect("refused");
    assert!(word_of(&refused).starts_with(words::NEEDS_CONFIRM), "{refused}");
    assert_eq!(snapshot(root.path()), before);
}

/// Every row of 14.6 that this delivery can reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_status_table() {
    let row = |s: &VaultStatus| (s.storage.clone(), s.vault.clone(), s.opens, s.closed, s.why_not.clone());
    let is = |storage: &str, vault: &str, opens: bool, closed: bool, why: Option<&str>| {
        (storage.to_string(), vault.to_string(), opens, closed, why.map(str::to_string))
    };

    // none: bound to nothing.
    let nothing = tempfile::tempdir().expect("root");
    let unbound = Device::new(Stand::Secret(1, K1)).await;
    let status = unbound.settle(nothing.path()).await;
    assert_eq!(row(&status), is("none", "none", false, false, None));
    // The messenger is told `unknown`: another device of the account may
    // sync into a vault this one does not see (seventh review, S4).
    assert_eq!(unbound.pq.note(), VaultNote { vault: "unknown".into(), closed: false, exposed: vec![], bound: false, moved_at: 0 });
    assert_eq!(kept_status(&unbound.db).await, Some(status));

    // own: a storage of the user's, under a passphrase a person typed.
    let own = Device::new(Stand::Secret(1, K1)).await;
    settings::set(&own.db, "sync_backend", "folder").await.expect("backend");
    own.bind(&"0a".repeat(16), &Vmk([7; 32])).await;
    let status = own.settle(nothing.path()).await;
    assert_eq!(row(&status), is("own", "own", true, false, None));
    assert!(status.exposed.is_empty() && opens_by_nsec(&own.db).await);
    note_exposed(&own.db, &"0a".repeat(16), exposed::ESCROW_SHARES).await;
    assert_eq!(own.settle(nothing.path()).await.exposed, [exposed::ESCROW_SHARES]);
    assert_eq!(own.pq.note().vault, "own");
    assert!(snapshot(nothing.path()).is_empty(), "nothing is written into a storage of the user's");

    // v2, born: closed.
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    let status = a.settle(root.path()).await;
    assert_eq!(row(&status), is("cloud", "v2", true, true, None));
    assert_eq!(a.pq.note(), VaultNote { vault: "v2".into(), closed: true, exposed: vec![], bound: true, moved_at: 0 });
    assert!(!opens_by_nsec(&a.db).await);

    // moved: a vault made anew, as its origin says under the seal of the
    // secret, is closed alike for a device that meets it.
    let engine = Engine::with_key(Box::new(LocalDir::new(root.path())), &vmk, &vault_id, "writer");
    let born = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    let old = "0b".repeat(16);
    let mut moved = Origin::new(origin::kind::MOVED, 1_796_400_000, 1);
    moved.moves = 1;
    moved.from = Some(origin::From { vault_id: old.clone(), ancestors: vec![old], ..origin::From::default() });
    seal(&mut moved, &vault_id, &key(1, K1), &npub()).expect("sealed");
    engine.write_origin(&moved).await.expect("origin");
    let met = Device::new(Stand::Secret(1, K1)).await;
    met.bind(&vault_id, &vmk).await;
    let status = met.settle(root.path()).await;
    assert_eq!(row(&status), is("cloud", "v2", true, true, None));
    assert_eq!((status.since, status.exposed.len()), (1_796_400_000, 0));
    // The messenger learns when it was made anew: what lay in the vault
    // before, carried over, is of before this moment.
    assert_eq!(met.pq.note(), VaultNote { vault: "v2".into(), closed: true, exposed: vec![], bound: true, moved_at: 1_796_400_000 });
    // moved without the seal is nothing: a device that meets it does not
    // call the vault closed.
    moved.seal = None;
    engine.write_origin(&moved).await.expect("origin");
    let unsealed = Device::new(Stand::Secret(1, K1)).await;
    unsealed.bind(&vault_id, &vmk).await;
    let status = unsealed.settle(root.path()).await;
    assert_eq!(row(&status), is("cloud", "v2", true, false, None));
    assert_eq!(status.exposed, [exposed::ORIGIN_UNVERIFIED]);
    // The start of a re-creation refuses a vault made anew whose origin
    // nothing vouches for: it is warned of, and not offered to be made
    // anew (eleventh review, 4).
    assert_eq!(
        (status.warning.as_deref(), status.remedy.as_deref()),
        (Some(warning::VAULT_EXPOSED), None)
    );
    engine.write_origin(&born).await.expect("origin");

    // escrow_shares: noted on one device, written into the origin, read
    // by every other, and never taken back.
    note_exposed(&a.db, &vault_id, exposed::ESCROW_SHARES).await;
    note_exposed(&a.db, &vault_id, exposed::ESCROW_SHARES).await;
    let status = a.settle(root.path()).await;
    assert_eq!(row(&status), is("cloud", "v2", true, false, None));
    assert_eq!(status.exposed, [exposed::ESCROW_SHARES]);
    assert_eq!(
        a.pq.note(),
        VaultNote { vault: "v2".into(), closed: false, exposed: vec![exposed::ESCROW_SHARES.into()], bound: true, moved_at: 0 }
    );
    // A device to be confirmed has no key to check the seal with: it
    // reads the word and says that it takes the rest on nobody's word.
    let b = Device::new(Stand::Unconfirmed(1)).await;
    b.bind(&vault_id, &vmk).await;
    let status = b.settle(root.path()).await;
    assert_eq!(row(&status), is("cloud", "v2", true, false, None));
    assert_eq!(status.exposed, [exposed::ESCROW_SHARES, exposed::ORIGIN_UNVERIFIED]);

    // newer: an origin of a later version; nothing is written.
    let mut later = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    later.v = origin::ORIGIN_VERSION + 1;
    engine.write_origin(&later).await.expect("origin");
    let before = snapshot(root.path());
    a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let status = a.settle(root.path()).await;
    assert_eq!(row(&status), is("cloud", "unknown", false, false, Some("newer")));
    assert_eq!(a.pq.note(), VaultNote { vault: "unknown".into(), closed: false, exposed: vec![], bound: true, moved_at: 0 });
    assert_eq!(snapshot(root.path()), before);

    // moved: the root points to a catalogue (the vault was made anew, the
    // device goes there at its next sync); rolled_back: it refused to;
    // unreachable: the root names another vault and no catalogue, or
    // nothing at all.
    let moved = tempfile::tempdir().expect("root");
    let pointer = "c1".repeat(16);
    let (root_manifest, _) = Manifest::create_with_id(&pointer, "a passphrase thrown away").expect("pointer");
    std::fs::write(moved.path().join("manifest.json"), root_manifest.to_json().expect("json")).expect("root");
    let status = b.settle(moved.path()).await;
    assert_eq!(row(&status), is("cloud", "unknown", false, false, Some("unreachable")));
    let catalogue = moved.path().join(catalogue_of(&pointer));
    std::fs::create_dir_all(&catalogue).expect("catalogue");
    std::fs::write(catalogue.join("manifest.json"), b"{}").expect("manifest");
    let before = snapshot(moved.path());
    let status = b.settle(moved.path()).await;
    assert_eq!(row(&status), is("cloud", "unknown", false, false, Some("moved")));
    settings::set(&b.db, "sync_last_error", "vault_rolled_back: the storage points to a vault behind").await.expect("set");
    let status = b.settle(moved.path()).await;
    assert_eq!(row(&status), is("cloud", "unknown", false, false, Some("rolled_back")));
    // A join is told nothing by the manifest of the root, which opens with
    // nothing: it goes on to the catalogue (crates/sync-host, join.rs).
    let joining = Device::new(Stand::Secret(1, K1)).await;
    let refused = joining.join(moved.path()).await.err().expect("refused");
    assert_eq!(word_of(&refused), AppError::other(SyncError::WrongPassphrase).to_string());
    assert_eq!(joining.pq.asked(), (0, 0));
    assert_eq!(snapshot(moved.path()), before);
    let status = b.settle(nothing.path()).await;
    assert_eq!(row(&status), is("cloud", "unknown", false, false, Some("unreachable")));
}

/// A restore by the twelve words takes the vault by the id and the key
/// the escrow names: the device stands before that very vault or is told
/// (14.4). With the secret of the escrow it is a holder and the vault is
/// closed for it; without, it reads with the key and wraps nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_vault_opens_after_the_twelve_words() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    a.settle(root.path()).await;
    let before = snapshot(root.path());

    let taken = |at: &Path| take(Box::new(LocalDir::new(at)), &vmk, &vault_id, "restored", None);
    taken(root.path()).await.expect("the vault the escrow names");

    // The escrow carried the secret.
    let holder = Device::new(Stand::Secret(1, K1)).await;
    holder.bind(&vault_id, &vmk).await;
    let status = holder.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.opens, status.closed), ("v2", true, true));
    // It kept the secret out (shares of the words are with other people).
    let unconfirmed = Device::new(Stand::Unconfirmed(1)).await;
    unconfirmed.bind(&vault_id, &vmk).await;
    let status = unconfirmed.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.opens), ("v2", true));
    assert_eq!(snapshot(root.path()), before);

    // The root points to a catalogue that holds the vault the escrow names:
    // it was made anew and the escrow followed it (14.4); the vault is
    // taken there and reads.
    let moved = tempfile::tempdir().expect("root");
    let pointer = "c1".repeat(16);
    let (root_manifest, _) = Manifest::create_with_id(&pointer, "a passphrase thrown away").expect("pointer");
    std::fs::write(moved.path().join("manifest.json"), root_manifest.to_json().expect("json")).expect("root");
    // A pointer to a catalogue that is not there holds no vault the device
    // can take: the vault the escrow names is not in this storage, and the
    // restore goes on without it (§7).
    let lost = taken(moved.path()).await.err().expect("no catalogue");
    assert!(lost.is(VAULT_ABSENT), "{lost}");
    let catalogue = moved.path().join(catalogue_of(&pointer));
    std::fs::create_dir_all(&catalogue).expect("catalogue");
    let (successor, successor_key) = Engine::create(Box::new(LocalDir::new(&catalogue)), &v1(), "creator")
        .await
        .expect("a vault in the catalogue");
    let successor_id = successor.vault_id().to_string();
    let before = snapshot(moved.path());
    let took = take(Box::new(LocalDir::new(moved.path())), &successor_key, &successor_id, "restored", None)
        .await
        .expect("the vault the escrow names, in its catalogue");
    assert_eq!((took.engine.vault_id(), took.vault_id.as_str()), (successor_id.as_str(), successor_id.as_str()));
    took.engine.read_every_log().await.expect("it reads where it lives");
    assert_eq!(snapshot(moved.path()), before);
    // The escrow still names the vault before: the catalogue holds another
    // one, made anew after it, and nothing came that vouches for it — the
    // device is to be confirmed, never told of a newer build (third review,
    // D1 b).
    let newer = taken(moved.path()).await.err().expect("made anew");
    assert!(newer.is(words::NEEDS_CONFIRM), "{newer}");
    assert_eq!(snapshot(moved.path()), before);
    // Bound by its id alone, the device remembers the catalogue at its
    // first look and does not call its own vault moved.
    let restored = Device::new(Stand::Unconfirmed(1)).await;
    restored.bind(&successor_id, &successor_key).await;
    let status = restored.settle(moved.path()).await;
    assert_eq!(config::load_root(&restored.db).await, pointer);
    assert_ne!(status.why_not.as_deref(), Some("moved"), "{status:?}");

    // Nothing there.
    let empty = tempfile::tempdir().expect("root");
    let gone = taken(empty.path()).await.err().expect("no vault");
    assert!(gone.is(VAULT_ABSENT), "{gone}");
    assert!(snapshot(empty.path()).is_empty());
    // Another vault in the root, made with the nsec alone: not the one the
    // escrow names, and nothing points from it to that one.
    let other = tempfile::tempdir().expect("root");
    Engine::create(Box::new(LocalDir::new(other.path())), &v1(), "another").await.expect("another vault");
    let before = snapshot(other.path());
    let elsewhere = taken(other.path()).await.err().expect("another vault");
    assert!(elsewhere.is(VAULT_ABSENT), "{elsewhere}");
    assert_eq!(snapshot(other.path()), before, "nothing written");
    // A root that holds something else than a vault, and a manifest that
    // does not read, stay out of reach: no vault is said to be absent
    // from a storage that was not read as one.
    for (name, bytes) in [("notes.txt", &b"not a vault"[..]), ("manifest.json", &b"not a manifest"[..])] {
        let foreign = tempfile::tempdir().expect("root");
        std::fs::write(foreign.path().join(name), bytes).expect("foreign");
        let refused = taken(foreign.path()).await.err().expect("foreign");
        assert!(refused.is(VAULT_UNREACHABLE), "{name}: {refused}");
    }
}

/// What a vault says of itself counts only under the seal of the secret
/// of the account (C3): who has the key of the vault and not the secret
/// can neither make it `born`, nor take a way round its passphrase out of
/// the origin, nor put an older origin in place of the newer one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forged_origin_does_not_close_the_vault() {
    // A vault of before, wrapped again by a holder: `rewrapped`, never closed.
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
        .await
        .expect("a vault of before");
    let vault_id = engine.vault_id().to_string();
    let a = Device::new(Stand::Secret(1, K1)).await;
    a.bind(&vault_id, &vmk).await;
    let status = a.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.closed), ("rewrapped", false));
    let genuine = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(genuine.seal.as_ref().map(|s| s.generation), Some(1));

    // Who has the key of the vault writes `born` over it: without a seal,
    // with the seal of the genuine origin, with a seal of its own making.
    let mut forged = Origin::new(origin::kind::BORN, genuine.at, 1);
    let stolen = Seal { generation: 1, mac: crate::nip98::hex(&[7; 32]) };
    for seal_of in [None, genuine.seal.clone(), Some(stolen)] {
        forged.seal = seal_of;
        engine.write_origin(&forged).await.expect("forged");
        let before = snapshot(root.path());
        // The device that knew the vault says what it accepted.
        let status = a.settle(root.path()).await;
        assert_eq!((status.vault.as_str(), status.closed), ("rewrapped", false), "{:?}", forged.seal);
        assert_eq!(status.exposed, [exposed::REWRAPPED_ONLY, exposed::ORIGIN_UNVERIFIED]);
        assert!(!a.pq.note().closed);
        // A holder that meets the vault takes the origin for nothing.
        let met = Device::new(Stand::Secret(1, K1)).await;
        met.bind(&vault_id, &vmk).await;
        let status = met.settle(root.path()).await;
        assert!(!status.closed, "{:?}", forged.seal);
        assert_eq!(status.exposed, [exposed::ORIGIN_UNVERIFIED]);
        // A device without the secret cannot tell, and says so.
        let without = Device::new(Stand::Unconfirmed(1)).await;
        without.bind(&vault_id, &vmk).await;
        let status = without.settle(root.path()).await;
        assert!(!status.closed && status.exposed.contains(&exposed::ORIGIN_UNVERIFIED.to_string()));
        assert_eq!(snapshot(root.path()), before, "nobody seals what it cannot vouch for");
    }
    engine.write_origin(&genuine).await.expect("put back");
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::REWRAPPED_ONLY]);

    // A vault a holder made: closed, until a way round its passphrase is
    // noted. The word is under the seal from then on.
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    assert!(a.settle(root.path()).await.closed);
    let clean = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    note_exposed(&a.db, &vault_id, exposed::ESCROW_SHARES).await;
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::ESCROW_SHARES]);
    let told = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(exposed_in(&told), [exposed::ESCROW_SHARES]);
    let b = Device::new(Stand::Secret(1, K1)).await;
    b.bind(&vault_id, &vmk).await;
    assert_eq!(b.settle(root.path()).await.exposed, [exposed::ESCROW_SHARES]);

    // The origin of before the word, genuine and sealed, is put back: a
    // device that read the word keeps it, says it and writes it again.
    let engine = Engine::with_key(Box::new(LocalDir::new(root.path())), &vmk, &vault_id, "writer");
    engine.write_origin(&clean).await.expect("rolled back");
    let status = b.settle(root.path()).await;
    assert_eq!((status.closed, status.exposed.as_slice()), (false, &[exposed::ESCROW_SHARES.to_string()][..]));
    let again = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(exposed_in(&again), [exposed::ESCROW_SHARES]);
    assert!(verified(&again, &vault_id, &VaultKeys { current: Some(key(1, K1)), ..VaultKeys::default() }, Some(&npub())));
    // The word taken out and the origin sealed by nobody: the device keeps
    // the word, and the origin that lacks it does not stand (third review,
    // C2): it is said, and nothing is sealed over it — the word goes
    // beside the seal only.
    let mut stripped = again.clone();
    stripped.exposed.clear();
    engine.write_origin(&stripped).await.expect("stripped");
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::ESCROW_SHARES, exposed::ORIGIN_UNVERIFIED]);
    let left = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!((left.exposed.len(), left.seal.clone(), left.revision), (0, stripped.seal.clone(), stripped.revision));
    // Gone altogether: the holder writes it again from what it accepted.
    std::fs::remove_file(root.path().join(origin::ORIGIN_KEY)).expect("gone");
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::ESCROW_SHARES]);
    let written = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(exposed_in(&written), [exposed::ESCROW_SHARES]);
    assert!(written.revision > 0);
    // A device that accepted the origin before takes the one written again.
    assert_eq!(b.settle(root.path()).await.exposed, [exposed::ESCROW_SHARES]);

    // A device without the secret adds what it knows beside the seal,
    // which goes on checking; a holder takes the word under the seal.
    let without = Device::new(Stand::Unconfirmed(1)).await;
    without.bind(&vault_id, &vmk).await;
    note_exposed(&without.db, &vault_id, "told_by_a_device_without_the_secret").await;
    without.settle(root.path()).await;
    let beside = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(exposed_in(&beside), [exposed::ESCROW_SHARES]);
    assert_eq!(beside.noted.len(), 1);
    assert_eq!(beside.seal, again.seal, "the seal is not the device's to make");
    let status = a.settle(root.path()).await;
    assert_eq!(status.exposed, [exposed::ESCROW_SHARES, "told_by_a_device_without_the_secret"]);
    let taken = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(exposed_in(&taken).len(), 2);
    assert!(taken.noted.is_empty());

    // A holder of a later generation that never accepted the line on a
    // fresh answer carries nothing of it under its own seal (third review,
    // C1 b); the one that did seals it under the new generation.
    let c = Device::new(Stand::Secret(2, K2)).await;
    c.pq.earlier.lock().unwrap().push((1, K1));
    c.bind(&vault_id, &vmk).await;
    c.settle(root.path()).await;
    let kept = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(kept.seal, taken.seal, "a line it never accepted is not sealed anew");
    b.pq.earlier.lock().unwrap().push((1, K1));
    b.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let status = b.settle(root.path()).await;
    assert_eq!((status.generation, status.exposed.len()), (2, 2));
    // A holder whose secret is a generation behind the seal leaves it.
    let ahead = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(ahead.seal.as_ref().map(|s| s.generation), Some(2));
    a.pq.set(Stand::Secret(1, K1), None);
    note_exposed(&a.db, &vault_id, "told_by_a_device_behind").await;
    let status = a.settle(root.path()).await;
    assert_eq!(status.exposed.len(), 3);
    let left = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(left.seal, ahead.seal);
    assert_eq!(left.noted.iter().map(|e| e.why.as_str()).collect::<Vec<_>>(), ["told_by_a_device_behind"]);
}

/// The module vouches for a successor only by its seal (C3): a vault in
/// the catalogue the root points to is one a device moves to when its
/// origin says `moved` from the device's own vault under the seal of the
/// secret, and opens with the passphrase v2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_module_vouches_only_for_a_sealed_successor() {
    let old = "0b".repeat(16);
    let a = Device::new(Stand::Secret(1, K1)).await;
    let folder = tempfile::tempdir().expect("catalogue");
    let (vault_id, vmk) = a.create(folder.path()).await;
    let storage = LocalDir::new(folder.path());
    let manifest = manifest_of(folder.path()).await;
    let engine = Engine::with_key(Box::new(LocalDir::new(folder.path())), &vmk, &vault_id, "writer");
    let moved = |ancestors: &[&str], sealed_by: Option<(u32, [u8; 32])>| {
        let mut origin = Origin::new(origin::kind::MOVED, 5, 1);
        origin.moves = ancestors.len() as u32;
        let ancestors: Vec<String> = ancestors.iter().map(|a| a.to_string()).collect();
        origin.from = Some(origin::From { vault_id: ancestors[0].clone(), ancestors, ..origin::From::default() });
        if let Some((generation, k)) = sealed_by {
            seal(&mut origin, &vault_id, &key(generation, k), &npub()).expect("sealed");
        }
        origin
    };
    async fn vouched(device: &Device, storage: &LocalDir, manifest: &Manifest, from: &str) -> Result<Successor, String> {
        successor(&device.sources(), storage, manifest, from).await.map_err(|e| e.to_string())
    }

    // No origin at all, as the vault was made.
    let refused = vouched(&a, &storage, &manifest, &old).await.err().expect("no origin");
    assert!(refused.starts_with(config::WORD_ROLLED_BACK), "{refused}");
    // Sealed, of the vault of the device: vouched for.
    let elder = "0c".repeat(16);
    engine.write_origin(&moved(&[&old, &elder], Some((1, K1)))).await.expect("origin");
    let asked = a.pq.asked().1;
    let found = vouched(&a, &storage, &manifest, &old).await.expect("the successor");
    assert_eq!((found.vmk.0, found.moves), (vmk.0, 2));
    assert_eq!(found.ancestors, [old.clone(), elder.clone()]);
    assert!(vouched(&a, &storage, &manifest, &elder).await.is_ok(), "a device two vaults behind");
    // One fresh answer in a run of the app is enough while the device holds
    // the generation of the seal (fourth review, C1 cost); a change of the
    // secret or of the standing forgets it.
    assert_eq!(a.pq.asked().1, asked + 1, "asked once in this run");
    forget_fresh(&a.db).await;
    assert!(vouched(&a, &storage, &manifest, &old).await.is_ok());
    assert_eq!(a.pq.asked().1, asked + 2, "asked again after a change");
    // Of another vault.
    let refused = vouched(&a, &storage, &manifest, &"0d".repeat(16)).await.err().expect("not from this vault");
    assert!(refused.starts_with(config::WORD_ROLLED_BACK), "{refused}");
    // Without the seal, under a seal of another secret, `born` under the seal.
    for (forged, case) in [
        (moved(&[&old], None), "unsealed"),
        (moved(&[&old], Some((1, KX))), "another secret"),
        (moved(&[&old], Some((2, K2))), "a generation the device has no key of"),
    ] {
        engine.write_origin(&forged).await.expect("origin");
        let refused = vouched(&a, &storage, &manifest, &old).await.err().expect(case);
        assert!(refused.starts_with(config::WORD_ROLLED_BACK), "{case}: {refused}");
    }
    let mut born = Origin::new(origin::kind::BORN, 5, 1);
    seal(&mut born, &vault_id, &key(1, K1), &npub()).expect("sealed");
    engine.write_origin(&born).await.expect("origin");
    let refused = vouched(&a, &storage, &manifest, &old).await.err().expect("born is no successor");
    assert!(refused.starts_with(config::WORD_ROLLED_BACK), "{refused}");

    // A device to be confirmed is told to be confirmed; one with another
    // secret, that; one that knows no record has nothing to open it with.
    engine.write_origin(&moved(&[&old], Some((1, K1)))).await.expect("origin");
    let unconfirmed = Device::new(Stand::Unconfirmed(1)).await;
    let refused = vouched(&unconfirmed, &storage, &manifest, &old).await.err().expect("no secret");
    assert!(refused.starts_with(words::NEEDS_CONFIRM), "{refused}");
    let other = Device::new(Stand::Secret(1, KX)).await;
    let refused = vouched(&other, &storage, &manifest, &old).await.err().expect("another secret");
    assert!(refused.starts_with(words::OTHER_SECRET), "{refused}");
    let bare = Device::new(Stand::None).await;
    let refused = vouched(&bare, &storage, &manifest, &old).await.err().expect("no record");
    assert!(refused.starts_with(config::WORD_ROLLED_BACK), "{refused}");

    // A move stands on a fresh answer of the relays that the secret of the
    // seal is the account's now (third review, C1 a): a device that missed
    // a reset holds the key of before and its seal checks. No answer: no
    // move, asked again later; another secret now: to be confirmed.
    let behind = Device::new(Stand::Secret(1, K1)).await;
    behind.pq.set(Stand::Secret(1, K1), None);
    let refused = vouched(&behind, &storage, &manifest, &old).await.err().expect("no answer");
    assert!(refused.starts_with(words::RELAYS_UNREACHABLE), "{refused}");
    behind.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(2, K2)));
    let refused = vouched(&behind, &storage, &manifest, &old).await.err().expect("reset since");
    assert!(refused.starts_with(words::NEEDS_CONFIRM), "{refused}");
    // Below the floor of a leak, neither the passphrase v2 nor the seal of
    // a generation counts (C1 c).
    let floored = Device::new(Stand::Secret(1, K1)).await;
    *floored.pq.leak_before.lock().unwrap() = Some(2);
    assert!(vouched(&floored, &storage, &manifest, &old).await.is_err(), "the key of a leaked generation");
    let sealed = moved(&[&old], Some((1, K1)));
    let keys = VaultKeys { current: Some(key(1, K1)), leak_before: Some(2), ..VaultKeys::default() };
    assert!(!verified(&sealed, &vault_id, &keys, Some(&npub())));
    let keys = VaultKeys { current: Some(key(1, K1)), leak_before: Some(1), ..VaultKeys::default() };
    assert!(verified(&sealed, &vault_id, &keys, Some(&npub())));

    // A vault under the passphrase of before in a catalogue is never a
    // successor: that passphrase is not tried there.
    let planted = tempfile::tempdir().expect("catalogue");
    let (_, planted_vmk) =
        Engine::create(Box::new(LocalDir::new(planted.path())), &v1(), "planter").await.expect("planted");
    let planted_manifest = manifest_of(planted.path()).await;
    let planted_storage = LocalDir::new(planted.path());
    let refused = successor(&a.sources(), &planted_storage, &planted_manifest, &old).await.err().expect("planted");
    assert!(word_of(&refused).starts_with(words::OTHER_SECRET), "{refused}");
    let refused = unlock(&a.sources(), &planted_storage, &planted_manifest, Ask { catalogue: true, accept_v1: Some(manifest_sha256(&planted_manifest)) })
        .await
        .err()
        .expect("never by the passphrase of before");
    assert!(word_of(&refused).starts_with(words::OTHER_SECRET), "{refused}");
    let refused = unlock(&bare.sources(), &planted_storage, &planted_manifest, Ask { catalogue: true, accept_v1: Some(manifest_sha256(&planted_manifest)) })
        .await
        .err()
        .expect("never by the passphrase of before");
    assert_eq!(word_of(&refused), AppError::other(SyncError::WrongPassphrase).to_string());
    assert_eq!(opens_with(&planted_manifest, &v1()), Some(planted_vmk.0), "it would have opened");
}

/// A vault that opens only with the passphrase of the nsec alone, met by
/// a device that knows the account has a key record, may be one put there
/// by whoever computed the nsec (C4): the join is refused with
/// `vault_downgraded` and goes on only on the person's word. A device
/// that knows no record joins as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_planted_v1_vault_needs_the_persons_word() {
    let root = tempfile::tempdir().expect("root");
    let (_, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "planter").await.expect("planted");
    let before = snapshot(root.path());
    for stand in [Stand::Secret(1, K1), Stand::Unconfirmed(1)] {
        let device = Device::new(stand).await;
        let refused = device.join(root.path()).await.err().expect("refused");
        assert!(word_of(&refused).starts_with(words::DOWNGRADED), "{stand:?}: {refused}");
        assert_eq!(device.pq.asked(), (0, 0), "{stand:?}: what the device holds tells, no relay");
        // The page reads the word until the device is bound.
        let status = device.settle(root.path()).await;
        assert_eq!((status.vault.as_str(), status.opens, status.why_not.as_deref()), ("unknown", false, Some("downgraded")));
        // The status names the manifest refused; a word for another one is
        // no word for this (third review, minors).
        let shown = manifest_sha256(&manifest_of(root.path()).await);
        assert_eq!(status.refused_manifest, Some(crate::nip98::hex(&shown)), "{stand:?}");
        let refused = device
            .join_asking(root.path(), Ask { catalogue: false, accept_v1: Some([7u8; 32]) })
            .await
            .err()
            .expect("a word for another manifest");
        assert!(word_of(&refused).starts_with(words::DOWNGRADED), "{stand:?}: {refused}");
        // The person said to join the one shown.
        let joined = device.join_asking(root.path(), Ask { catalogue: false, accept_v1: Some(shown) }).await.expect("joined");
        assert_eq!(joined.0, vmk.0, "{stand:?}");
        assert_eq!(settings::get(&device.db, REFUSED_KEY).await, None);
    }
    // No record here: the relays are asked once (third review, C3); they
    // say «no record», and the join is the way of before.
    let bare = Device::new(Stand::None).await;
    assert_eq!(bare.join(root.path()).await.expect("joined").0, vmk.0);
    assert_eq!(bare.pq.asked(), (0, 1));
    // They know a record: a device that holds no secret hears of a record
    // and is to be confirmed, whatever secret the record is of (the relays
    // never give the secret, fifth review, B).
    for (now, expected) in [(Stand::Secret(1, K1), words::NEEDS_CONFIRM), (Stand::Unconfirmed(1), words::NEEDS_CONFIRM)] {
        let late = Device::new(Stand::None).await;
        late.pq.set(Stand::None, Some(now));
        let refused = late.join(root.path()).await.err().expect("a record on the relays");
        assert!(word_of(&refused).starts_with(expected), "{now:?}: {refused}");
    }
    assert_eq!(snapshot(root.path()), before);

    // A holder joins its own vault under the passphrase v2 with no word.
    let own = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (_, own_vmk) = a.create(own.path()).await;
    let second = Device::new(Stand::Secret(1, K1)).await;
    assert_eq!(second.join(own.path()).await.expect("joined").0, own_vmk.0);
}

/// A device that holds no secret and knows no record joins a vault under
/// the passphrase of before while the relays are silent, as before, and
/// marked (fourth review, C3, the coordinator's default): a cycle asks
/// them again, once an hour (seventh review, F10); «no record» lifts the
/// mark, a record stops the cycles —
/// nothing more is read or written there — until the person's word for
/// this very manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_join_while_the_relays_are_silent_is_asked_again_once_an_hour() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "planter").await.expect("planted");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let before = snapshot(root.path());
    let shown = manifest_sha256(&manifest_of(root.path()).await);
    // A device without a secret that hears of a record is to be confirmed,
    // whatever secret the record is of.
    for (record, expected) in [(Stand::Unconfirmed(1), words::NEEDS_CONFIRM), (Stand::Secret(1, K1), words::NEEDS_CONFIRM)] {
        let device = Device::new(Stand::None).await;
        device.pq.set(Stand::None, Some(record));
        device.pq.look_fails.store(true, Ordering::SeqCst);
        assert_eq!(device.join(root.path()).await.expect("joined on silence").0, vmk.0);
        device.bind(&vault_id, &vmk).await;
        assert!(device.settle(root.path()).await.pq_unverified, "{record:?}");
        // Silence again: the cycle goes on, still marked.
        check_bound(&device.sources(), &vault_id, None, true).await.expect("silence stops nothing");
        assert_eq!(device.pq.asked().1, 2, "asked again");
        // An hour later the relays answer with a record: the cycle stops,
        // and stays stopped when they are silent again.
        settings::set(&device.db, PQ_ASKED_KEY, &format!("{vault_id} 0")).await.expect("an hour later");
        device.pq.look_fails.store(false, Ordering::SeqCst);
        let refused = check_bound(&device.sources(), &vault_id, None, true).await.expect_err("a record");
        assert!(word_of(&refused).starts_with(expected), "{record:?}: {refused}");
        device.pq.look_fails.store(true, Ordering::SeqCst);
        assert!(check_bound(&device.sources(), &vault_id, None, true).await.is_err(), "{record:?}: stays stopped");
        let status = device.settle(root.path()).await;
        assert_eq!(status.why_not.as_deref(), expected.strip_prefix("vault_"), "{record:?}");
        // The refusal says it all: no warning beside it (tenth review, 8).
        assert_eq!(status.warning, None, "{record:?}");
        assert_eq!(status.refused_manifest, Some(crate::nip98::hex(&shown)));
        assert!(!status.pq_unverified);
        assert_eq!(snapshot(root.path()), before, "nothing written");
        // The person's word for this manifest: the cycles go on.
        let ask = Ask { catalogue: false, accept_v1: Some(shown) };
        assert_eq!(device.join_asking(root.path(), ask).await.expect("joined").0, vmk.0);
        check_bound(&device.sources(), &vault_id, None, true).await.expect("the person's word");
    }
    // «No record» lifts the mark.
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::None));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    device.bind(&vault_id, &vmk).await;
    device.pq.look_fails.store(false, Ordering::SeqCst);
    check_bound(&device.sources(), &vault_id, None, true).await.expect("no record");
    assert!(!device.settle(root.path()).await.pq_unverified);
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None);
}

/// A device joined while the relays were silent and holds a secret of
/// generation 1 later — turned on here, or confirmed with no question to
/// the relays between the record and the confirm (seventh review, F3):
/// nothing tells the two apart, and neither is a word about the vault. It
/// stands on `downgraded` with the manifest named and writes nothing,
/// silent relays or not; the person's `accept_v1` lets it wrap and sync.
/// Before, «generation 1 and no record heard» lifted the mark for both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn joined_on_silence_then_holding_a_secret_waits_for_the_word() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::None));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    device.bind(&vault_id, &vmk).await;
    assert!(device.settle(root.path()).await.pq_unverified);
    // The secret of generation 1 is here; no question ran since the join.
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    let before = snapshot(root.path());
    let storage = LocalDir::new(root.path());
    for silent in [true, false] {
        device.pq.look_fails.store(silent, Ordering::SeqCst);
        let refused = check_bound(&device.sources(), &vault_id, Some(&storage), true).await.expect_err("no word yet");
        assert!(word_of(&refused).starts_with(words::DOWNGRADED), "{silent}: {refused}");
    }
    let status = device.settle(root.path()).await;
    let shown = manifest_sha256(&manifest_of(root.path()).await);
    assert_eq!((status.opens, status.why_not.as_deref()), (false, Some("downgraded")), "{status:?}");
    assert_eq!(status.refused_manifest, Some(crate::nip98::hex(&shown)));
    assert_eq!(snapshot(root.path()), before, "nothing wrapped before the word");
    // The person's word for this manifest.
    let ask = Ask { catalogue: false, accept_v1: Some(shown) };
    assert_eq!(device.join_asking(root.path(), ask).await.expect("the word").0, vmk.0);
    check_bound(&device.sources(), &vault_id, Some(&storage), true).await.expect("after the word");
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None);
    let status = device.settle(root.path()).await;
    assert!(!status.pq_unverified);
    assert_eq!((status.vault.as_str(), status.opens), ("rewrapped", true), "{status:?}");
    let manifest = manifest_of(root.path()).await;
    assert_eq!(opens_with(&manifest, &v2(&K1, 1, &vault_id)), Some(vmk.0));
}

/// A holder of the secret meets a vault of the account that opens only by
/// the passphrase of the nsec — a device restored by its twelve words whose
/// escrow named a vault the storage does not hold, then joining what it
/// holds (§7): `vault_downgraded` with the manifest named, and on the
/// person's word for it the device is bound and never refused again. The
/// vault stays as it is, waiting for a copy of the secret
/// (`rewrap_waits_copy`), until the escrow written under the binding names
/// it with the secret: then it is wrapped under the secret (`rewrapped`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_holder_that_says_a_v1_vault_is_its_own_waits_for_a_copy_then_wraps_it() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let before = snapshot(root.path());
    let device = Device::new(Stand::Secret(1, K1)).await;
    device.pq.no_copy.store(true, Ordering::SeqCst);

    let refused = device.join(root.path()).await.err().expect("refused");
    assert!(word_of(&refused).starts_with(words::DOWNGRADED), "{refused}");
    let status = device.settle(root.path()).await;
    let shown = crate::nip98::hex(&manifest_sha256(&manifest_of(root.path()).await));
    assert_eq!((status.why_not.as_deref(), status.refused_manifest.as_deref()), (Some("downgraded"), Some(shown.as_str())));

    // The word, with the hash the status named.
    let accept_v1 = config::accepted_manifest(status.refused_manifest.as_deref()).expect("64 hex");
    let joined = device.join_asking(root.path(), Ask { catalogue: false, accept_v1 }).await.expect("joined");
    assert_eq!(joined.0, vmk.0);
    device.bind(&vault_id, &joined).await;
    let storage = LocalDir::new(root.path());
    for _ in 0..2 {
        check_bound(&device.sources(), &vault_id, Some(&storage), true).await.expect("no refusal after the word");
        let status = device.settle(root.path()).await;
        assert_eq!(
            (status.vault.as_str(), status.opens, status.why_not.as_deref(), status.rewrap_waits_copy),
            ("v1", true, None, true),
            "{status:?}"
        );
        assert_eq!(status.refused_manifest, None);
    }
    assert_eq!(snapshot(root.path()), before, "nothing wrapped before a copy of the secret exists");

    // The escrow under the words names this vault with the secret now.
    note_escrow_secret(&device.db, &vault_id, 1, Some(mark_of(&K1))).await;
    let status = device.settle(root.path()).await;
    assert_eq!(
        (status.vault.as_str(), status.opens, status.why_not.as_deref(), status.rewrap_waits_copy),
        ("rewrapped", true, None, false),
        "{status:?}"
    );
    assert_eq!(opens_with(&manifest_of(root.path()).await, &v2(&K1, 1, &vault_id)), Some(vmk.0));
    check_bound(&device.sources(), &vault_id, Some(&storage), true).await.expect("every cycle after");
    assert!(device.join(root.path()).await.is_ok(), "a join again needs no word");
}

/// A device joined while the relays were silent, the protection turned on
/// from another device; the relays then tell of a record and the cycles
/// stop (`needs_confirm`). The person confirms the device. A holder had
/// wrapped the vault: it syncs again (fifth review, B, case 1). Nobody
/// had: a confirm is no word about the vault — the device stands on
/// `downgraded` with the manifest named, writes nothing, and syncs after
/// the person's `accept_v1` (sixth review, 2); before, it rewrapped the
/// manifest it sat in, planted or not, for every later holder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn joined_on_silence_then_confirmed_keeps_syncing() {
    for wrapped_first in [false, true] {
        let root = tempfile::tempdir().expect("root");
        let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
        let vault_id = engine.vault_id().to_string();
        drop(engine);
        let phone = Device::new(Stand::None).await;
        phone.pq.set(Stand::None, Some(Stand::Secret(1, K1)));
        phone.pq.look_fails.store(true, Ordering::SeqCst);
        phone.join(root.path()).await.expect("joined on silence");
        phone.bind(&vault_id, &vmk).await;
        phone.pq.look_fails.store(false, Ordering::SeqCst);
        let refused = check_bound(&phone.sources(), &vault_id, None, true).await.expect_err("a record");
        assert!(word_of(&refused).starts_with(words::NEEDS_CONFIRM), "{refused}");
        if wrapped_first {
            let holder = Device::new(Stand::Secret(1, K1)).await;
            holder.bind(&vault_id, &vmk).await;
            assert_eq!(holder.settle(root.path()).await.vault, "rewrapped");
        }
        // Confirmed: the secret is installed here.
        phone.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
        let storage = LocalDir::new(root.path());
        let bound = check_bound(&phone.sources(), &vault_id, Some(&storage), true).await;
        if !wrapped_first {
            let refused = bound.expect_err("a confirm is no word about the vault");
            assert!(word_of(&refused).starts_with(words::DOWNGRADED), "{refused}");
            let before = snapshot(root.path());
            let status = phone.settle(root.path()).await;
            let shown = manifest_sha256(&manifest_of(root.path()).await);
            assert_eq!((status.opens, status.why_not.as_deref()), (false, Some("downgraded")), "{status:?}");
            assert_eq!(status.refused_manifest, Some(crate::nip98::hex(&shown)));
            assert_eq!(snapshot(root.path()), before, "nothing rewrapped");
            let refused = check_bound(&phone.sources(), &vault_id, None, false).await.expect_err("every reader");
            assert!(word_of(&refused).starts_with(words::DOWNGRADED), "{refused}");
            // The person's word for this manifest (the 2е screen).
            let ask = Ask { catalogue: false, accept_v1: Some(shown) };
            assert_eq!(phone.join_asking(root.path(), ask).await.expect("the word").0, vmk.0);
        } else {
            bound.expect("confirmed after a holder wrapped");
        }
        check_bound(&phone.sources(), &vault_id, Some(&storage), true).await.expect("confirmed");
        assert_eq!(settings::get(&phone.db, UNVERIFIED_KEY).await, None);
        let status = phone.settle(root.path()).await;
        assert_eq!((status.vault.as_str(), status.opens, status.why_not), ("rewrapped", true, None), "{wrapped_first}");
        check_bound(&phone.sources(), &vault_id, None, true).await.expect("every cycle after");
    }
}

/// A join whose question «what does this device hold» fails while the
/// relays are silent is refused, never marked (sixth review, 2): a device
/// that held a secret would be marked, and its secret then lift the mark
/// as gained.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_join_whose_held_fails_is_not_marked() {
    let root = tempfile::tempdir().expect("root");
    Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "planter").await.expect("planted");
    let device = Device::new(Stand::Secret(1, K1)).await;
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.pq.held_fails.store(true, Ordering::SeqCst);
    assert!(device.join(root.path()).await.is_err(), "no answer of what is held");
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None);
}

/// A join on silence that never bound leaves the mark of its vault; a
/// binding to another vault is no join of that one, and a later binding
/// of it by key (the twelve words, a link) does not meet the old mark
/// (seventh review, F6). Before, the mark stood hidden and came back with
/// the binding by key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_binding_to_another_vault_wipes_the_mark_of_a_failed_join() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "planter").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    assert!(settings::get(&device.db, UNVERIFIED_KEY).await.is_some(), "the join failed after its unlock");
    device.bind("another", &vmk).await;
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None, "a binding to another vault");
    // Later the vault is bound by key, and the relays answer.
    device.bind(&vault_id, &vmk).await;
    device.pq.look_fails.store(false, Ordering::SeqCst);
    check_bound(&device.sources(), &vault_id, None, true).await.expect("no mark of a join that never bound");
}

/// The status names the manifest read now: the person's word must fit
/// what lies there, not what lay at the join (seventh review, F6).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_status_names_the_manifest_read_now() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "planter").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    device.bind(&vault_id, &vmk).await;
    device.pq.look_fails.store(false, Ordering::SeqCst);
    check_bound(&device.sources(), &vault_id, None, true).await.expect_err("a record");
    // The manifest is wrapped again under the same passphrase: new bytes.
    let at_join = manifest_sha256(&manifest_of(root.path()).await);
    engine.rewrap_manifest(&vmk, &v1()).await.expect("rewrapped");
    let now = manifest_sha256(&manifest_of(root.path()).await);
    assert_ne!(at_join, now);
    let status = device.settle(root.path()).await;
    assert_eq!(status.refused_manifest, Some(crate::nip98::hex(&now)), "{status:?}");
}

/// The look of the vault wakes on each event of the lock that may have
/// opened it — not on `Locked` — and once every hour: a session that
/// started behind a closed lock is looked at when it opens, and a vault
/// another device changed is looked at again (seventh review, S2, S9).
/// The hour is short here; nothing is timed.
#[tokio::test]
async fn the_look_wakes_when_the_lock_may_have_opened_and_every_hour() {
    use veydan_lock::Event;
    let (events, heard) = tokio::sync::broadcast::channel(8);
    let (woke, mut wakes) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(lock_and_hour(Some(heard), Duration::from_millis(20), move |why| {
        let _ = woke.send(why);
    }));
    for event in [Event::Locked, Event::Unlocked, Event::Changed, Event::Reset] {
        events.send(event).expect("sent");
    }
    let (mut lock, mut hour) = (0, 0);
    while lock < 3 || hour < 1 {
        let why = tokio::time::timeout(Duration::from_secs(30), wakes.recv()).await.expect("woken").expect("open");
        match why {
            Woken::Lock => lock += 1,
            Woken::Hour => hour += 1,
        }
    }
    // `Locked` woke nothing: no fourth wake of the lock is waiting.
    tokio::task::yield_now().await;
    while let Ok(why) = wakes.try_recv() {
        assert_eq!(why, Woken::Hour, "Locked wakes nothing");
    }
    task.abort();
}

/// A holder asks the relays before it makes a vault (seventh review, S11):
/// a record of another generation refuses it (`vault_needs_confirm`), and
/// silence makes it wait (`vault_relays_unreachable`) — a vault under a
/// generation the account no longer has would open for nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_holder_asks_the_relays_before_it_makes_a_vault() {
    let device = Device::new(Stand::Secret(1, K1)).await;
    device.pq.set(Stand::Secret(1, K1), None);
    let silent = new_vault(&device.sources()).await.err().expect("silence makes it wait");
    assert!(word_of(&silent).starts_with(words::RELAYS_UNREACHABLE), "{silent}");
    assert_eq!(settings::get(&device.db, MADE_KEY).await, None, "nothing remembered");
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(2, K2)));
    let other = new_vault(&device.sources()).await.err().expect("another generation");
    assert!(word_of(&other).starts_with(words::NEEDS_CONFIRM), "{other}");
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    assert!(new_vault(&device.sources()).await.is_ok(), "the relays name its secret");
}

/// A marked device without a secret asks the relays again at most once an
/// hour while they stay silent, not at every cycle (seventh review, F10).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_marked_device_asks_the_silent_relays_once_an_hour() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::None));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    device.bind(&vault_id, &vmk).await;
    let before = device.pq.freshes.load(Ordering::SeqCst);
    for _ in 0..3 {
        check_bound(&device.sources(), &vault_id, None, true).await.expect("silence: the cycle goes on");
    }
    assert_eq!(device.pq.freshes.load(Ordering::SeqCst) - before, 1, "one ask");
    // An hour later (the time of the last ask put back): asked again, and
    // «no record» lifts the mark.
    settings::set(&device.db, PQ_ASKED_KEY, &format!("{vault_id} 0")).await.expect("put back");
    device.pq.look_fails.store(false, Ordering::SeqCst);
    check_bound(&device.sources(), &vault_id, None, true).await.expect("no record");
    assert_eq!(device.pq.freshes.load(Ordering::SeqCst) - before, 2);
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None);
}

/// A question that failed before any relay heard it (the messenger not
/// there, its store not read) is no ask of the hour: the next cycle asks
/// again, and «no record» then lifts the mark at once (eighth review, 10).
/// Before, the ask was noted before it was made, and a failure kept the
/// mark for the hour.
#[tokio::test]
async fn a_question_that_failed_is_no_ask_of_the_hour() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::None));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    device.bind(&vault_id, &vmk).await;
    device.pq.look_fails.store(false, Ordering::SeqCst);
    device.pq.fresh_errs.store(true, Ordering::SeqCst);
    let before = device.pq.freshes.load(Ordering::SeqCst);
    check_bound(&device.sources(), &vault_id, None, true).await.expect("a failure stops nothing");
    device.pq.fresh_errs.store(false, Ordering::SeqCst);
    check_bound(&device.sources(), &vault_id, None, true).await.expect("no record");
    assert_eq!(device.pq.freshes.load(Ordering::SeqCst) - before, 2, "asked again at once");
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None, "the mark is lifted");
}

/// A marked device that holds a secret probes the manifest by v2 once per
/// manifest and generation, not at every look (seventh review, F7): the
/// probe is a key derivation of a second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_probe_by_v2_is_made_once_a_manifest() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::None));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(root.path()).await.expect("joined on silence");
    device.bind(&vault_id, &vmk).await;
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    let storage = LocalDir::new(root.path());
    let before = device.pq.keyed.load(Ordering::SeqCst);
    for _ in 0..3 {
        check_bound(&device.sources(), &vault_id, Some(&storage), false).await.expect_err("downgraded");
    }
    assert_eq!(device.pq.keyed.load(Ordering::SeqCst) - before, 1, "one probe for one manifest");
    // Another manifest is probed again.
    engine.rewrap_manifest(&vmk, &v1()).await.expect("rewrapped");
    check_bound(&device.sources(), &vault_id, Some(&storage), false).await.expect_err("downgraded");
    assert_eq!(device.pq.keyed.load(Ordering::SeqCst) - before, 2);
}

/// The question «is this device the holder now», asked before a wrap, keeps
/// the fresh answer of this run as the question of a successor does: a
/// second one in the same run, for the same key, asks the relays no more
/// (fifth review, K); a change of the secret forgets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_holder_now_is_asked_of_the_relays_once_a_run() {
    let device = Device::new(Stand::Secret(1, K1)).await;
    assert!(is_holder_now(&device.sources(), 1).await);
    assert!(is_holder_now(&device.sources(), 1).await);
    assert_eq!(device.pq.asked().1, 1, "the fresh answer of this run is kept");
    assert!(!is_holder_now(&device.sources(), 2).await, "another generation is asked");
    forget_fresh(&device.db).await;
    assert!(is_holder_now(&device.sources(), 1).await);
    assert_eq!(device.pq.asked().1, 3);
}

/// A join writes the mark in `unlock`, while the device is still bound to
/// the vault before; the binding comes at the end of the join. A look of
/// the status, a course or a cycle of the old vault in between must not
/// wipe the mark of the new one (sixth review, 1): the planted vault would
/// be trusted for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_look_between_the_unlock_and_the_binding_keeps_the_mark() {
    let (old, planted) = (tempfile::tempdir().expect("old"), tempfile::tempdir().expect("planted"));
    let (engine, old_vmk) = Engine::create(Box::new(LocalDir::new(old.path())), &v1(), "before").await.expect("old");
    let old_id = engine.vault_id().to_string();
    drop(engine);
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(planted.path())), &v1(), "planter").await.expect("planted");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let device = Device::new(Stand::None).await;
    device.pq.set(Stand::None, Some(Stand::None));
    device.bind(&old_id, &old_vmk).await;
    // The join of the planted vault while the relays are silent: unlocked,
    // not bound yet; the look of the status and a cycle of the old vault
    // run meanwhile.
    device.pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
    device.pq.look_fails.store(true, Ordering::SeqCst);
    device.join(planted.path()).await.expect("joined on silence");
    device.settle(old.path()).await;
    check_bound(&device.sources(), &old_id, None, true).await.expect("the old vault is not marked");
    device.bind(&vault_id, &vmk).await;
    // The relays tell of a record: the planted vault is refused.
    device.pq.look_fails.store(false, Ordering::SeqCst);
    let refused = check_bound(&device.sources(), &vault_id, None, true).await.expect_err("still marked");
    assert!(word_of(&refused).starts_with(words::NEEDS_CONFIRM), "{refused}");
}

/// The mark is of the binding (fifth review, B): a leave forgets it, so do
/// a binding to another vault and a join of the vault not by the
/// passphrase of before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mark_goes_with_the_binding() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "before").await.expect("v1");
    let vault_id = engine.vault_id().to_string();
    drop(engine);
    let marked = || async {
        let device = Device::new(Stand::None).await;
        device.pq.set(Stand::None, Some(Stand::Unconfirmed(1)));
        device.pq.look_fails.store(true, Ordering::SeqCst);
        device.join(root.path()).await.expect("joined on silence");
        device.bind(&vault_id, &vmk).await;
        device.pq.look_fails.store(false, Ordering::SeqCst);
        check_bound(&device.sources(), &vault_id, None, true).await.expect_err("a record");
        assert!(settings::get(&device.db, UNVERIFIED_KEY).await.is_some());
        device
    };
    // A leave forgets it.
    let device = marked().await;
    veydan_sync_host::join::leave(&device.db, &veydan_sync_host::Registry::new()).await.expect("left");
    device.settle(root.path()).await;
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None, "left");
    // Another vault asked about: not marked, and the mark of this one is
    // hidden, not wiped (sixth review, 1).
    let device = marked().await;
    check_bound(&device.sources(), "another", None, true).await.expect("not marked");
    assert!(settings::get(&device.db, UNVERIFIED_KEY).await.is_some(), "another vault wipes nothing");
    // A join of this vault by the passphrase v2: a holder wrapped it, and
    // the person's word to the device (a link) brought the secret.
    let device = marked().await;
    let holder = Device::new(Stand::Secret(1, K1)).await;
    holder.bind(&vault_id, &vmk).await;
    holder.settle(root.path()).await;
    device.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    device.join(root.path()).await.expect("joined by v2");
    assert_eq!(settings::get(&device.db, UNVERIFIED_KEY).await, None, "joined not by v1");
}

/// The first acceptance of an origin stands on a fresh answer of the
/// relays (third review, C1 a): without one nothing is kept, and the next
/// look that hears them keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_is_first_accepted_on_a_fresh_answer() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    assert!(a.settle(root.path()).await.closed);
    let b = Device::new(Stand::Secret(1, K1)).await;
    b.pq.set(Stand::Secret(1, K1), None);
    b.bind(&vault_id, &vmk).await;
    b.settle(root.path()).await;
    assert!(settings::get(&b.db, ACCEPTED_KEY).await.is_none(), "nothing kept without an answer");
    b.pq.set(Stand::Secret(1, K1), Some(Stand::Secret(1, K1)));
    b.settle(root.path()).await;
    assert!(settings::get(&b.db, ACCEPTED_KEY).await.is_some());
}

/// A manifest a key of an earlier generation unwraps is not closed (third
/// review, minors): whoever has that key opens it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vault_wrapped_under_a_generation_before_is_not_closed() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    assert!(a.settle(root.path()).await.closed);
    let b = Device::new(Stand::Secret(2, K2)).await;
    b.pq.earlier.lock().unwrap().push((1, K1));
    b.pq.set(Stand::Secret(2, K2), None);
    b.bind(&vault_id, &vmk).await;
    let status = b.settle(root.path()).await;
    assert!(status.opens && !status.closed, "{status:?}");
}

/// An origin below what a device accepted does not say what it accepted
/// (third review, C2): a lower revision, or a word the device read missing.
#[test]
fn an_origin_below_what_was_accepted_does_not_say_as_it() {
    let mut origin = Origin::new(origin::kind::BORN, 1, 1);
    origin.revision = 2;
    origin.expose(exposed::ESCROW_SHARES, 5);
    let accepted = Accepted {
        vault_id: "v".into(),
        kind: origin.kind.clone(),
        ancestors: Vec::new(),
        moves: 0,
        exposed: origin.exposed.clone(),
        lived: 1,
        revision: 2,
        replaced: None,
    };
    assert!(accepted.says_as(&origin));
    let mut older = origin.clone();
    older.revision = 1;
    assert!(!accepted.says_as(&older));
    let mut fewer = origin.clone();
    fewer.exposed.clear();
    assert!(!accepted.says_as(&fewer));
    let mut later = origin.clone();
    later.revision = 3;
    later.expose(exposed::PQ_RESET, 6);
    assert!(accepted.says_as(&later));
}

/// A secret made anew because the old one may be in other hands leaves
/// the vault that lived under the old one exposed (`pq_reset`) until the
/// vault is made anew; a secret made anew because it was lost does not
/// (C5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_for_a_leak_leaves_the_vault_exposed() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    assert!(a.settle(root.path()).await.closed);

    // Lost: wrapped and sealed again under the new secret, closed as it was.
    a.pq.set(Stand::Secret(2, K2), Some(Stand::Secret(2, K2)));
    let status = a.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.closed, status.generation), ("v2", true, 2));
    let origin = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(origin.seal.as_ref().map(|s| s.generation), Some(2));
    assert_eq!(opens_with(&manifest_of(root.path()).await, &v2(&K2, 2, &vault_id)), Some(vmk.0));
    // The lowest generation it lived under is under the seal (third review,
    // C1): a device that meets the vault first after a reset for a leak of
    // generation 1 calls it exposed, though its wrap is of generation 2.
    assert_eq!((origin.generation, origin.lived, origin.revision), (2, 1, 1));
    let met = Device::new(Stand::Secret(2, K2)).await;
    *met.pq.leak_before.lock().unwrap() = Some(2);
    met.bind(&vault_id, &vmk).await;
    let status = met.settle(root.path()).await;
    assert!(!status.closed && status.exposed.contains(&exposed::PQ_RESET.to_string()), "{status:?}");

    // Leaked: the vault lived under the generations before the new one.
    a.pq.set(Stand::Secret(3, K3), Some(Stand::Secret(3, K3)));
    *a.pq.leak_before.lock().unwrap() = Some(3);
    let status = a.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.closed, status.generation), ("v2", false, 3));
    assert_eq!(status.exposed, [exposed::PQ_RESET]);
    // Warned of, and lifted by making it anew (tenth review, 2).
    assert_eq!(status.warning.as_deref(), Some(warning::VAULT_EXPOSED));
    assert_eq!(status.remedy.as_deref(), Some(remedy::RECREATE));
    assert!(!a.pq.note().closed);
    assert_eq!(opens_with(&manifest_of(root.path()).await, &v2(&K3, 3, &vault_id)), Some(vmk.0));
    // Under the seal, where the other devices read it; and it stays.
    let origin = origin_of(root.path(), &vault_id, &vmk).await.expect("origin");
    assert_eq!(exposed_in(&origin), [exposed::PQ_RESET]);
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::PQ_RESET]);
    let b = Device::new(Stand::Secret(3, K3)).await;
    b.bind(&vault_id, &vmk).await;
    let status = b.settle(root.path()).await;
    assert_eq!((status.closed, status.exposed.as_slice()), (false, &[exposed::PQ_RESET.to_string()][..]));
    // One more reset, for a lost secret: the word does not go.
    a.pq.set(Stand::Secret(4, K1), Some(Stand::Secret(4, K1)));
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::PQ_RESET]);

    // A vault made under the secret of after the reset never lived under
    // the one that leaked.
    let fresh = tempfile::tempdir().expect("root");
    a.create(fresh.path()).await;
    let status = a.settle(fresh.path()).await;
    assert_eq!((status.closed, status.exposed.len()), (true, 0));

    // Made anew (14.3): the vault that lived under the leaked secret is
    // carried into one that never did, and the word goes with the old one.
    a.bind(&vault_id, &vmk).await;
    assert_eq!(a.settle(root.path()).await.exposed, [exposed::PQ_RESET]);
    let boxed = crate::fake::MemoryBox::default();
    let place = root.path().to_path_buf();
    let open = move |_: &str| Ok(Box::new(LocalDir::new(&place)) as Box<dyn Storage>);
    let sources = a.sources();
    let ground = crate::recreate::Ground { sources: &sources, boxed: &boxed, open: &open, halt: None, escrow: None, store: None, refresh: None };
    let server = crate::recreate::Server {
        layout: 2,
        state: crate::api::AccountState::Free,
        pools: vec![("text".into(), 0, 100), ("files".into(), 0, 100)],
        total: None,
        as_of: 0,
    };
    let moved = crate::recreate::start(&ground, &server, &|_: &str| true).await.expect("made anew");
    assert_eq!(moved.stage, crate::recreate::stage::SWITCHED);
    let (successor,): (String,) =
        sqlx::query_as("SELECT to_id FROM cloud_vault_move").fetch_one(&a.db).await.expect("the course");
    let key = veydan_shell::seams::LockBox::get(&boxed, crate::recreate::KEY_TO).await.expect("box").expect("the key of the new vault");
    let successor_key = Vmk(key[..].try_into().expect("32 bytes"));
    // The creator, which knows of the leak, and another holder, both bound
    // to the new vault: closed, no word.
    a.bind(&successor, &successor_key).await;
    let status = a.settle(root.path()).await;
    assert_eq!((status.vault.as_str(), status.closed, status.exposed.len()), ("v2", true, 0), "{status:?}");
    let c = Device::new(Stand::Secret(4, K1)).await;
    c.bind(&successor, &successor_key).await;
    let status = c.settle(root.path()).await;
    assert_eq!((status.closed, status.exposed.len()), (true, 0), "{status:?}");
}

/// A bound device that holds no secret and knows no record of the account
/// reads the manifest of its vault: once a holder wrapped the vault again
/// it no longer says `v1` (row 66 of the list). It asks no relay and
/// writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bound_device_without_the_secret_looks_at_the_manifest() {
    let root = tempfile::tempdir().expect("root");
    let (engine, vmk) = Engine::create(Box::new(LocalDir::new(root.path())), &v1(), "device-a")
        .await
        .expect("a vault of before");
    let vault_id = engine.vault_id().to_string();
    let bare = Device::new(Stand::None).await;
    bare.pq.set(Stand::None, None);
    bare.bind(&vault_id, &vmk).await;
    assert_eq!(bare.settle(root.path()).await.vault, "v1");

    // Another device of the account turned the protection on and wrapped
    // the vault again.
    let a = Device::new(Stand::Secret(1, K1)).await;
    a.bind(&vault_id, &vmk).await;
    assert_eq!(a.settle(root.path()).await.vault, "rewrapped");
    let before = snapshot(root.path());

    let status = bare.settle(root.path()).await;
    assert_eq!((status.storage.as_str(), status.vault.as_str(), status.opens, status.closed), ("cloud", "rewrapped", true, false));
    assert_eq!(status.exposed, [exposed::REWRAPPED_ONLY, exposed::ORIGIN_UNVERIFIED]);
    assert_eq!(bare.pq.note().vault, "rewrapped");
    assert!(!opens_by_nsec(&bare.db).await, "the key no longer travels under NIP-44 alone");
    assert_eq!(bare.pq.asked(), (0, 0), "no relay is asked");
    assert_eq!(snapshot(root.path()), before, "nothing is written");
    // The try is spent once per manifest.
    let facts = settings::get(&bare.db, FACTS_KEY).await;
    assert_eq!(bare.settle(root.path()).await, status);
    assert_eq!(settings::get(&bare.db, FACTS_KEY).await, facts);
}

/// A storage that fails where `at` says (the method, the key), with what
/// `how` gives.
struct Failing {
    inner: LocalDir,
    at: fn(&str, &str) -> bool,
    how: fn() -> SyncError,
}

impl Failing {
    fn check(&self, method: &str, key: &str) -> veydan_sync::Result<()> {
        match (self.at)(method, key) {
            true => Err((self.how)()),
            false => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl Storage for Failing {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.check("list", prefix)?;
        self.inner.list(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.check("get", key)?;
        self.inner.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        self.check("put", key)?;
        self.inner.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.check("delete", key)?;
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.check("exists", key)?;
        self.inner.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        self.check("put", key)?;
        self.inner.put_if_absent(key, data).await
    }
}

/// What the storage of Veydan Cloud answers when the messenger cannot read
/// the key that signs its requests (`sync::sync_error`: `storage` of the
/// seams is `Disk`).
fn key_unread() -> SyncError {
    SyncError::Disk("storage: the secret of the identity is missing".into())
}

/// A request for the origin that was never signed says nothing of the
/// vault: the look fails with the storage's word and the successor is not
/// judged. Before, only `Storage` and `Auth` were «not read», and a
/// failure of the signer's own keeping of the key (told as `Disk`) was
/// read as an origin that does not open: the vault «unreachable», the
/// successor «rolled back».
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_asked_for_with_no_signature_is_no_verdict_of_the_vault() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    assert!(a.settle(root.path()).await.opens);
    let noted = a.pq.note();
    let failing = || Failing {
        inner: LocalDir::new(root.path()),
        at: |method, key| method == "get" && key.ends_with(origin::ORIGIN_KEY),
        how: key_unread,
    };
    let failed = settle(&a.sources(), || Ok(Box::new(failing()) as Box<dyn Storage>)).await.expect_err("no verdict");
    assert_eq!(failed.code, code::STORAGE, "{failed}");
    assert_eq!(a.pq.note(), noted, "nothing new is told of the vault");

    // A successor: sealed, made from the vault of the device.
    let old = "0b".repeat(16);
    let engine = Engine::with_key(Box::new(LocalDir::new(root.path())), &vmk, &vault_id, "writer");
    let mut origin = Origin::new(origin::kind::MOVED, 5, 1);
    origin.moves = 1;
    origin.from = Some(origin::From { vault_id: old.clone(), ancestors: vec![old.clone()], ..origin::From::default() });
    seal(&mut origin, &vault_id, &key(1, K1), &npub()).expect("sealed");
    engine.write_origin(&origin).await.expect("origin");
    let manifest = manifest_of(root.path()).await;
    assert!(successor(&a.sources(), &LocalDir::new(root.path()), &manifest, &old).await.is_ok());
    let refused = successor(&a.sources(), &failing(), &manifest, &old).await.err().expect("not read").to_string();
    assert!(!refused.contains(config::WORD_ROLLED_BACK), "{refused}");
    assert!(refused.contains("the secret of the identity is missing"), "{refused}");
}

/// Row 154 of §11: whether the root is a pointer — a manifest that opens
/// with nothing, whose catalogue holds the vault made anew — is asked of
/// the storage, and a question that failed is no «it is not one». Before,
/// a join of a pointer on a device to be confirmed was refused
/// `vault_needs_confirm` and the refusal kept for the screen, and the
/// look of a device bound to the vault before told it «unreachable», when
/// all that happened was a request that did not come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pointer_that_could_not_be_asked_of_is_not_read_as_no_pointer() {
    let moved = tempfile::tempdir().expect("root");
    let pointer = "c1".repeat(16);
    let (root_manifest, _) = Manifest::create_with_id(&pointer, "a passphrase thrown away").expect("pointer");
    std::fs::write(moved.path().join("manifest.json"), root_manifest.to_json().expect("json")).expect("root");
    let catalogue = moved.path().join(catalogue_of(&pointer));
    std::fs::create_dir_all(&catalogue).expect("catalogue");
    std::fs::write(catalogue.join("manifest.json"), b"{}").expect("manifest");
    let failing = || Failing {
        inner: LocalDir::new(moved.path()),
        at: |method, key| method == "exists" && key.ends_with("/manifest.json"),
        how: || SyncError::Storage("head: the request timed out".into()),
    };

    // A join.
    let joining = Device::new(Stand::Unconfirmed(1)).await;
    let manifest = manifest_of(moved.path()).await;
    let failed = unlock(&joining.sources(), &failing(), &manifest, Ask::default()).await.err().expect("not answered");
    assert!(failed.to_string().contains("the request timed out"), "{failed}");
    assert_eq!(settings::get(&joining.db, REFUSED_KEY).await, None, "no refusal is kept");
    // Answered: the join goes on to the catalogue.
    let refused = joining.join(moved.path()).await.err().expect("a pointer");
    assert_eq!(word_of(&refused), AppError::other(SyncError::WrongPassphrase).to_string());
    assert_eq!(settings::get(&joining.db, REFUSED_KEY).await, None);

    // The look of a device bound to the vault before.
    let elsewhere = tempfile::tempdir().expect("the vault before");
    let b = Device::new(Stand::Secret(1, K1)).await;
    let (old, vmk) = b.create(elsewhere.path()).await;
    b.bind(&old, &vmk).await;
    let failed = settle(&b.sources(), || Ok(Box::new(failing()) as Box<dyn Storage>)).await.expect_err("not answered");
    assert_eq!(failed.code, code::STORAGE, "{failed}");
    assert!(b.pq.noted.lock().unwrap().is_none(), "nothing is told of the vault");
    assert_eq!(b.settle(moved.path()).await.why_not.as_deref(), Some("moved"));
}

/// The fourth review of the branch, m4, at the look: lifts under which
/// nothing stands go above the number an origin keeps, and the one this
/// device still owes stays.
#[tokio::test]
async fn a_look_drops_the_lifts_above_the_number_an_origin_keeps() {
    let d = Device::new(Stand::Secret(1, K1)).await;
    let db = &d.db;
    let mut origin = Origin::new(origin::kind::BORN, 1, 1);
    for n in 0..origin::ESCROW_OVER_LIFTS_KEPT + 8 {
        origin.lift_escrow_over(&format!("{n:04}"), 1);
    }
    let last = format!("{:04}", origin::ESCROW_OVER_LIFTS_KEPT + 7);
    settings::set_json(db, OVER_GONE_KEY, &BTreeMap::from([("0000".to_string(), origin::ESCROW_OVER_FOR_GOOD)]))
        .await
        .expect("owed");
    assert!(settle_over(db, "vault", &mut origin).await, "the origin is written");
    assert_eq!(origin.escrow_over_lifted.len(), origin::ESCROW_OVER_LIFTS_KEPT);
    assert_eq!((origin.escrow_over_lifted_to("0000"), origin.escrow_over_lifted_to("0001")), (1, 0));
    assert_eq!(origin.escrow_over_lifted_to(&last), 1);
    assert!(!settle_over(db, "vault", &mut origin).await, "and nothing more goes");
}

/// The third review of the branch, M2, at the seam between a look and
/// what the device keeps of it: the flag of an escrow written over is
/// told only by an origin that carries its sign — a vault with no origin
/// tells nobody, and before, the flag was marked told all the same and
/// then taken for lifted — and a lift the device owes is done only once
/// the origin carries it. A sign that stood at the last look is put into
/// an origin that lacks it, in the same vault, and only a lift stops that.
#[tokio::test]
async fn a_flag_is_told_only_by_an_origin_that_carries_its_sign() {
    let d = Device::new(Stand::Secret(1, K1)).await;
    let db = &d.db;
    let flag = Overwritten { address: "words".into(), vault_id: "before".into(), told: None };
    settings::set_json(db, OVERWRITTEN_KEY, &flag).await.expect("the flag");
    // A vault with no origin.
    over_settled(db, "vault", None).await;
    assert_eq!(escrow_overwritten(db, None).await, Some(flag.clone()), "untold");
    assert!(escrow_old_build(db).await, "and the status tells of the flag");
    // An origin: the look puts the sign in, and the flag is told as the
    // sign the origin carries.
    let mut origin = Origin::new(origin::kind::BORN, 1, 1);
    assert!(settle_over(db, "vault", &mut origin).await);
    assert_eq!(origin.escrow_over_at("words"), Some(1));
    over_settled(db, "vault", Some(&origin)).await;
    let told = Told { vault: "vault".into(), count: 1 };
    assert_eq!(escrow_overwritten(db, None).await.and_then(|f| f.told), Some(told));
    assert_eq!(signs_known(db).await.get("words"), Some(&1), "what a judgement of the origins is made with");
    // The same vault read without the sign — another's write took it
    // away: put in again, twice over (the flag, and what the look kept).
    let mut lost = Origin::new(origin::kind::BORN, 1, 1);
    assert!(settle_over(db, "vault", &mut lost).await);
    assert_eq!(lost.escrow_over_at("words"), Some(1));
    assert!(!settle_over(db, "vault", &mut lost).await, "nothing to write when it is there");
    over_settled(db, "vault", Some(&lost)).await;
    // The person's word: of the count this device knows, owed until the
    // look that follows it.
    old_build_gone(db).await.expect("the word");
    assert!(escrow_overwritten(db, None).await.is_none(), "the flag of this device goes with the word");
    assert_eq!(owed_lifts(db).await.get("words"), Some(&1));
    assert!(signs_known(db).await.is_empty(), "what the word reaches is no sign of this device any more");
    // Written over the sign it reaches, and done then.
    let mut written = lost.clone();
    assert!(settle_over(db, "vault", &mut written).await);
    assert!(!written.escrow_over_stands() && written.escrow_over_lifted_to("words") == 1);
    over_settled(db, "vault", Some(&written)).await;
    assert!(owed_lifts(db).await.is_empty());
    assert!(!escrow_old_build(db).await);
    // Lifted: what the device knew is not put in again.
    let mut again = written.clone();
    assert!(!settle_over(db, "vault", &mut again).await);
    assert!(!again.escrow_over_stands());

    // m2: a word lifts the count it knew and nothing told since. The
    // origin was lifted to 1 by another device meanwhile, and an escrow
    // read after that counts 2.
    settings::set_json(db, OVER_GONE_KEY, &BTreeMap::from([("words".to_string(), 1u32)])).await.expect("owed");
    let mut later = written.clone();
    assert_eq!(later.escrow_over_seen("words"), Some(2));
    assert!(!settle_over(db, "vault", &mut later).await, "nothing to write");
    assert_eq!(later.escrow_over_at("words"), Some(2), "the sighting after the word stands");
    over_settled(db, "vault", Some(&later)).await;
    assert!(owed_lifts(db).await.is_empty(), "the word is spent");
    let kept: Option<Over> = settings::get_json(db, OVER_KEY).await;
    assert_eq!(kept.map(|over| over.signs), Some(BTreeMap::from([("words".to_string(), 2u32)])), "kept as standing");

    // m4: a lift is a line of the origin for good, so it is written only
    // over a sign. A word with no sign there is spent and writes nothing,
    // and what this device knew is not put in again in that look.
    let other = Device::new(Stand::Secret(1, K1)).await;
    let db = &other.db;
    let told = Overwritten { told: Some(Told { vault: "vault".into(), count: 1 }), ..flag.clone() };
    settings::set_json(db, OVERWRITTEN_KEY, &told).await.expect("the flag");
    over_settled(db, "vault", Some(&lost)).await;
    old_build_gone(db).await.expect("the word");
    let mut bare = Origin::new(origin::kind::BORN, 1, 1);
    assert!(!settle_over(db, "vault", &mut bare).await);
    assert!(bare.escrow_over.is_empty() && bare.escrow_over_lifted.is_empty());
    over_settled(db, "vault", Some(&bare)).await;
    assert!(owed_lifts(db).await.is_empty());
    // A sighting this device never told is withdrawn by the word, and
    // owes nothing.
    settings::set_json(db, OVERWRITTEN_KEY, &flag).await.expect("the flag");
    old_build_gone(db).await.expect("the word");
    assert!(escrow_overwritten(db, None).await.is_none() && owed_lifts(db).await.is_empty());

    // Words issued anew by this device: owed until an origin carries the
    // lift, which is written only over a sign of the words before; no
    // flag of those words is told again meanwhile, in whichever vault.
    settings::set_json(db, OVERWRITTEN_KEY, &flag).await.expect("the flag");
    words_issued_anew(db, "words").await;
    assert!(escrow_overwritten(db, None).await.is_none());
    settings::set_json(db, OVERWRITTEN_KEY, &flag).await.expect("the flag of a look made meanwhile");
    let mut next = Origin::new(origin::kind::MOVED, 2, 1);
    assert!(!settle_over(db, "next", &mut next).await, "no sign there: no line written");
    assert!(next.escrow_over.is_empty() && next.escrow_over_lifted.is_empty());
    assert!(escrow_overwritten(db, None).await.is_none(), "under words issued anew no sign stands again");
    over_settled(db, "next", Some(&next)).await;
    assert_eq!(owed_lifts(db).await.get("words"), Some(&origin::ESCROW_OVER_FOR_GOOD), "owed still");
    // A device that has not heard told the sign: lifted for good now.
    assert_eq!(next.escrow_over_seen("words"), Some(1));
    assert!(settle_over(db, "next", &mut next).await);
    assert_eq!(next.escrow_over_lifted_to("words"), origin::ESCROW_OVER_FOR_GOOD);
    assert!(!next.escrow_over_stands());
    over_settled(db, "next", Some(&next)).await;
    assert!(owed_lifts(db).await.is_empty());

    // A vault with no origin: words issued anew stay owed until an origin
    // carries their lift (the fourth review, m5); a word of the person is
    // spent there too — kept, it would lift what an origin to come is
    // told after it (the fifth review, n4).
    let owed = BTreeMap::from([("words".to_string(), 1u32), ("before".to_string(), origin::ESCROW_OVER_FOR_GOOD)]);
    settings::set_json(db, OVER_GONE_KEY, &owed).await.expect("owed");
    over_settled(db, "bare", None).await;
    assert_eq!(owed_lifts(db).await, BTreeMap::from([("before".to_string(), origin::ESCROW_OVER_FOR_GOOD)]));
    other.db.close().await;
}

/// The flag as a build of this branch kept it for a day (`told` a yes or
/// no) reads as a flag not told yet, and is told anew.
#[tokio::test]
async fn a_flag_in_the_shape_of_a_day_is_told_anew() {
    let d = Device::new(Stand::Secret(1, K1)).await;
    let kept = r#"{"address":"words","vault_id":"before","generation":3,"told":true}"#;
    settings::set(&d.db, OVERWRITTEN_KEY, kept).await.expect("kept");
    let flag = escrow_overwritten(&d.db, None).await.expect("the flag reads");
    assert_eq!((flag.address.as_str(), flag.told), ("words", None));
    settings::set(&d.db, OVER_GONE_KEY, "1").await.expect("kept");
    assert!(owed_lifts(&d.db).await.is_empty());
}

/// The network down while a restore or a link takes the vault on Veydan
/// Cloud (QA 2026-12-10, F5): `no_host`, which passes and is tried again —
/// not `vault_unreachable`, «the storage is out of reach from this
/// device», which offers to go on without it. A storage that answers and
/// refuses is still out of reach.
#[tokio::test]
async fn a_cloud_out_of_reach_on_the_way_is_no_host_not_a_storage_out_of_reach() {
    /// The storage of Veydan Cloud as it fails when no host answers, or with `refusal`.
    struct Down(Option<&'static str>);
    impl Down {
        fn fail(&self, what: &str) -> SyncError {
            match self.0 {
                Some(refusal) => SyncError::Storage(format!("{what}: {refusal}")),
                None => SyncError::Storage(format!(
                    "{what}: {} (https://eu-1-media.example.net/vault: tcp connect error: Network is unreachable (os error 101))",
                    veydan_sync::storage_cloud::NO_HOST_ANSWERED
                )),
            }
        }
    }
    #[async_trait::async_trait]
    impl Storage for Down {
        async fn list(&self, _prefix: &str) -> veydan_sync::Result<Vec<String>> {
            Err(self.fail("list"))
        }
        async fn get(&self, _key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
            Err(self.fail("get"))
        }
        async fn put(&self, _key: &str, _data: &[u8]) -> veydan_sync::Result<()> {
            Err(self.fail("put"))
        }
        async fn delete(&self, _key: &str) -> veydan_sync::Result<()> {
            Err(self.fail("delete"))
        }
    }
    let e = take(Box::new(Down(None)), &Vmk([7; 32]), "a-vault", "restored", None).await.err().unwrap();
    assert_eq!(e.code, code::NO_HOST, "{}", e.message);
    let e = take(Box::new(Down(Some("403 Forbidden"))), &Vmk([7; 32]), "a-vault", "restored", None).await.err().unwrap();
    assert_eq!(e.code, VAULT_UNREACHABLE, "{}", e.message);
}

/// ST-1 and ST-2 of the QA of 2026-12-10 on iOS: what is known without a
/// look is no answer made under another binding or another account. A join
/// the person accepted after a refusal showed the refusal again, its button
/// live, while sync already ran; a device back from another account showed
/// what was said before it left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_known_follows_the_binding_and_the_account() {
    let root = tempfile::tempdir().expect("root");
    let a = Device::new(Stand::Secret(1, K1)).await;
    let (vault_id, vmk) = a.create(root.path()).await;
    let closed = a.settle(root.path()).await;
    assert!(closed.closed, "{closed:?}");
    assert_eq!(known_status(&a.db).await, Some(closed.clone()));

    // Refused while bound to nothing, then joined by the person's word.
    let b = Device::new(Stand::Secret(1, K1)).await;
    settings::set(&b.db, REFUSED_KEY, "vault_downgraded").await.expect("refused");
    let refused = b.settle(root.path()).await;
    assert_eq!(refused.why_not.as_deref(), Some("downgraded"), "{refused:?}");
    assert_eq!(known_status(&b.db).await, Some(refused));
    b.bind(&vault_id, &vmk).await;
    let known = known_status(&b.db).await.expect("known");
    assert_eq!(
        (known.storage.as_str(), known.vault.as_str(), known.opens, known.why_not.as_deref(), known.remedy.as_deref()),
        ("cloud", "unknown", true, None, None),
        "{known:?}"
    );
    // The look of now is what is known then.
    let looked = b.settle(root.path()).await;
    assert_eq!(known_status(&b.db).await, Some(looked));

    // Another account noted on `a`: what was said under the one before is
    // not said, until its own look.
    settings::set(&a.db, ACCOUNT_KEY, "another").await.expect("account");
    let known = known_status(&a.db).await.expect("known");
    assert_eq!((known.vault.as_str(), known.closed), ("unknown", false), "{known:?}");
}
