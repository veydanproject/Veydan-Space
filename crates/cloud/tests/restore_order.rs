// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Scenario 3 of internal/cloud-recovery.md §7 on two data files: the vault
//! of a device A whose lock is behind a password nobody remembers, a fake
//! vstore on loopback (axum) holding the escrow, and a clean device B with
//! the 12 words and an identity of the messenger over the real lock — a
//! fake without relays that keeps its nsec where `HostSecretStore` of
//! messenger-app keeps it (the box `messenger`, key `identity.nsec`) and
//! answers as it answers (`SecretsLocked` while the vault is closed or does
//! not open); the module `cloud` depends on no crate of the messenger, in
//! its tests either (platform-spec 6.1).
//!
//! The six steps in their order leave the messenger with its key; the order
//! the contract forbids (the identity before the key row of the vault)
//! leaves it in `SecretsLocked` — the failure the contract describes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::Engine as _;
use secp256k1::schnorr::Signature;
use secp256k1::{Secp256k1, XOnlyPublicKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use veydan_cloud::escrow::{self, EscrowStore, HttpEscrowStore};
use veydan_cloud::restore::{
    self, adopt_and_bind, LockOutcome, MemorySigner, NewSecret, Phase, RestoreEnv, Taken, Vault,
};
use veydan_core::{db, BoxFuture, Core, Directory, Schema};
use veydan_lock::Lock;
use veydan_recovery::{Escrow, LockKey, RecoveryKey, RecoveryParams, Storage, SyncKeys};
use veydan_shell::seams::{
    code, pq_code, CloudError, CloudReach, Http, HttpRequest, HttpResponse, LockBox, PqAccount,
    PqAdopted, PqCarried, PqHeld, SeamFuture, Signer, StorageHost, VaultHosts,
};
use veydan_sync::{Engine, Hlc, LocalDir, LocalState, Op, Vmk};
use veydan_sync_host::{Host, Plan, Registry, States, Step};
use zeroize::Zeroizing;

const LOCK: Schema = Schema {
    module: "lock",
    steps: veydan_lock::SCHEMA_STEPS,
};
const ROWS: &[&str] = &["password_vault", "setting", "label"];
const PLAN: Plan = Plan {
    collect: &[Step::rows("rows", None, "app", ROWS)],
    apply: &[Step::rows("rows", None, "app", ROWS)],
    late: &[],
};
const NSEC: [u8; 32] = [0x42; 32];
const FORGOTTEN: &str = "the password nobody remembers";
const NEW_PIN: &str = "7777";

// ── The fake vstore ──────────────────────────────────────────────────────────

#[derive(Default)]
struct Objects {
    escrow: Mutex<HashMap<String, Vec<u8>>>,
    /// Requests seen, `(method, id)`.
    requests: Mutex<Vec<(String, String)>>,
    /// The host does not tell what the account holds (vstore before
    /// 0.4.2): its usage has no `escrow`.
    untold: Mutex<bool>,
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The pubkey of a NIP-98 header whose event verifies (NIP-01 id, Schnorr).
fn signer_of(headers: &HeaderMap, method: &str, url_path: &str) -> Option<String> {
    let header = headers.get("authorization")?.to_str().ok()?;
    let encoded = header.strip_prefix("Nostr ")?;
    let json = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    let event: Value = serde_json::from_slice(&json).ok()?;
    let pubkey = event["pubkey"].as_str()?;
    let tags = event["tags"].as_array()?;
    let tag = |name: &str| {
        tags.iter()
            .find(|t| t[0] == name)
            .and_then(|t| t[1].as_str())
    };
    // A write names its words after the path (`?was=…`, `?keep=…`): the
    // fake keeps one account and takes them all as a plain write.
    let u = tag("u")?;
    let path_of_u = if url_path.contains('?') { u } else { u.split('?').next()? };
    if tag("method")? != method || !path_of_u.ends_with(url_path) || event["kind"] != 27235 {
        return None;
    }
    let serial = serde_json::json!([0, pubkey, event["created_at"], 27235, tags, ""]);
    let id: [u8; 32] = Sha256::digest(serial.to_string().as_bytes()).into();
    if unhex(event["id"].as_str()?) != id {
        return None;
    }
    let key = XOnlyPublicKey::from_slice(&unhex(pubkey)).ok()?;
    let sig = Signature::from_slice(&unhex(event["sig"].as_str()?)).ok()?;
    Secp256k1::verification_only()
        .verify_schnorr(&sig, &id, &key)
        .ok()?;
    Some(pubkey.to_string())
}

fn error(status: StatusCode, word: &str) -> Response {
    (status, format!("{{\"error\":{{\"code\":\"{word}\"}}}}")).into_response()
}

async fn escrow_get(
    State(objects): State<Arc<Objects>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    objects.requests.lock().unwrap().push(("GET".into(), id.clone()));
    let Some(pubkey) = signer_of(&headers, "GET", &format!("/vault/v1/escrow/{id}")) else {
        return error(StatusCode::UNAUTHORIZED, "auth_invalid");
    };
    // vstore.md §8: the signer is not looked up; sha256(signer) is the id.
    let of_key: String = Sha256::digest(unhex(&pubkey))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if of_key != id {
        return error(StatusCode::NOT_FOUND, "not_found");
    }
    match objects.escrow.lock().unwrap().get(&id) {
        Some(body) => (StatusCode::OK, body.clone()).into_response(),
        None => error(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// `HEAD` by the identity (vstore.md §8): whether an escrow stands there.
/// The fake keeps one account, so any identity that signs is its owner.
async fn escrow_head(
    State(objects): State<Arc<Objects>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    objects.requests.lock().unwrap().push(("HEAD".into(), id.clone()));
    if signer_of(&headers, "HEAD", &format!("/vault/v1/escrow/{id}")).is_none() {
        return error(StatusCode::UNAUTHORIZED, "auth_invalid");
    }
    match objects.escrow.lock().unwrap().get(&id) {
        // The sha256 of the object, as vstore names it (vstore.md §8).
        Some(body) => {
            let sha: String = Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect();
            (StatusCode::OK, [("etag", format!("\"{sha}\""))]).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `GET /vault/v1/usage?escrow=1` (vstore.md §6): the escrows the account
/// holds now, by a host that speaks for every host of its bucket.
async fn usage(State(objects): State<Arc<Objects>>, headers: HeaderMap) -> Response {
    objects.requests.lock().unwrap().push(("GET".into(), "usage".into()));
    if signer_of(&headers, "GET", "/vault/v1/usage?escrow=1").is_none() {
        return error(StatusCode::UNAUTHORIZED, "auth_invalid");
    }
    if *objects.untold.lock().unwrap() {
        return (StatusCode::OK, "{}").into_response();
    }
    let mut ids: Vec<String> = objects.escrow.lock().unwrap().keys().cloned().collect();
    ids.sort();
    let body = serde_json::json!({ "escrow": { "records": ids.len(), "ids": ids, "across_hosts": true } });
    (StatusCode::OK, body.to_string()).into_response()
}

async fn escrow_put(
    State(objects): State<Arc<Objects>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    objects.requests.lock().unwrap().push(("PUT".into(), id.clone()));
    if signer_of(&headers, "PUT", &format!("/vault/v1/escrow/{id}")).is_none() {
        return error(StatusCode::UNAUTHORIZED, "auth_invalid");
    }
    if body.len() > 4096 {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
    }
    let created = objects.escrow.lock().unwrap().insert(id, body.to_vec()).is_none();
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    (status, "{}").into_response()
}

async fn escrow_delete(
    State(objects): State<Arc<Objects>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    objects.requests.lock().unwrap().push(("DELETE".into(), id.clone()));
    if signer_of(&headers, "DELETE", &format!("/vault/v1/escrow/{id}")).is_none() {
        return error(StatusCode::UNAUTHORIZED, "auth_invalid");
    }
    match objects.escrow.lock().unwrap().remove(&id) {
        Some(_) => StatusCode::NO_CONTENT.into_response(),
        None => error(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// vstore on loopback: `(base url, its objects)`.
async fn serve_vstore() -> (String, Arc<Objects>) {
    let objects = Arc::new(Objects::default());
    let app = Router::new()
        .route(
            "/vault/v1/escrow/{id}",
            get(escrow_get).head(escrow_head).put(escrow_put).delete(escrow_delete),
        )
        .route("/vault/v1/usage", get(usage))
        .with_state(objects.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base, objects)
}

/// The seams `Http` and `VaultHosts` of a device whose project is the fake.
struct Loopback {
    base: String,
    client: reqwest::Client,
}

impl Http for Loopback {
    fn reach(&self) -> SeamFuture<'_, CloudReach> {
        Box::pin(async move {
            Ok(CloudReach::Veydan {
                hosts: vec![self.base.clone()],
            })
        })
    }

    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(request.method.as_bytes())
                .map_err(|e| CloudError::new(code::BAD_REQUEST, e.to_string()))?;
            let mut builder = self.client.request(method, &request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder
                .body(request.body)
                .send()
                .await
                .map_err(|e| CloudError::new(code::TRANSPORT, e.to_string()))?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(n, v)| Some((n.as_str().to_string(), v.to_str().ok()?.to_string())))
                .collect();
            let body = response
                .bytes()
                .await
                .map_err(|e| CloudError::new(code::TRANSPORT, e.to_string()))?
                .to_vec();
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

impl VaultHosts for Loopback {
    fn storage_hosts(&self) -> SeamFuture<'_, Vec<StorageHost>> {
        Box::pin(async move {
            Ok(vec![StorageHost {
                url: format!("{}/vault", self.base),
                regions: vec!["eu".into()],
                priority: 1,
            }])
        })
    }
    fn send(&self, request: HttpRequest) -> SeamFuture<'_, HttpResponse> {
        <Self as Http>::send(self, request)
    }
}

// ── The devices ──────────────────────────────────────────────────────────────

/// The lock of a device, where the hooks of sync find it.
struct Locked(Lock);

impl States for Locked {
    fn state(&self, ty: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        (ty == std::any::TypeId::of::<Lock>()).then_some(&self.0 as _)
    }
}

/// What `IdentityService` of the messenger answers (`MessengerError`), as
/// far as the restore meets it.
#[derive(Debug, PartialEq, Eq)]
enum IdentityError {
    /// The host is locked: the box of the lock does not open.
    SecretsLocked,
    /// No identity on this device.
    NotLoggedIn,
    /// An identity exists already.
    Exists,
    Storage(String),
    Crypto(String),
}

/// `HostSecretStore::locked` of messenger-app: the words of the lock in the
/// messenger's.
fn locked(e: veydan_lock::Error) -> IdentityError {
    match e {
        veydan_lock::Error::VaultLocked | veydan_lock::Error::VaultMismatch => {
            IdentityError::SecretsLocked
        }
        veydan_lock::Error::Db(m) => IdentityError::Storage(m),
        other => IdentityError::Crypto(other.to_string()),
    }
}

/// The identity of the messenger without relays: `IdentityService` over
/// `HostSecretStore` — the nsec in the box `messenger` of the lock under
/// `identity.nsec`, the public half in a table of its own (here, a field).
struct FakeIdentity {
    lock: Arc<Locked>,
    npub: Mutex<Option<String>>,
}

impl FakeIdentity {
    const SECRET_KEY_REF: &'static str = "identity.nsec";

    /// `IdentityService::import_nsec`: refused while an identity exists or
    /// the host is locked; the secret goes into the box, the row after it.
    async fn import_nsec(&self, hex: &str) -> Result<(), IdentityError> {
        if self.npub.lock().unwrap().is_some() {
            return Err(IdentityError::Exists);
        }
        let secrets = self.lock.0.secret_box("messenger");
        if !secrets.is_unlocked() {
            return Err(IdentityError::SecretsLocked);
        }
        let bytes = unhex(hex);
        let nsec: [u8; 32] = bytes
            .try_into()
            .map_err(|_| IdentityError::Crypto("not 32 bytes".into()))?;
        let npub = veydan_recovery::rk::npub_of(&nsec)
            .ok_or_else(|| IdentityError::Crypto("not a key".into()))?;
        secrets
            .put(Self::SECRET_KEY_REF, &nsec)
            .await
            .map_err(locked)?;
        *self.npub.lock().unwrap() = Some(veydan_cloud::nip98::hex(&npub));
        Ok(())
    }

    /// `IdentityService::load_keys`: `NotLoggedIn` without a row,
    /// `SecretsLocked` when the host does not give the secret.
    async fn load_keys(&self) -> Result<[u8; 32], IdentityError> {
        let npub = self
            .npub
            .lock()
            .unwrap()
            .clone()
            .ok_or(IdentityError::NotLoggedIn)?;
        let bytes = self
            .lock
            .0
            .secret_box("messenger")
            .get(Self::SECRET_KEY_REF)
            .await
            .map_err(locked)?
            .ok_or_else(|| IdentityError::Crypto("secret missing".into()))?;
        let nsec: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| IdentityError::Crypto("not 32 bytes".into()))?;
        let of_secret = veydan_recovery::rk::npub_of(&nsec).map(|p| veydan_cloud::nip98::hex(&p));
        if of_secret.as_deref() != Some(npub.as_str()) {
            return Err(IdentityError::Crypto(
                "stored secret does not match identity".into(),
            ));
        }
        Ok(nsec)
    }

    /// `IdentityService::get`: the public half, if an identity was imported.
    fn get(&self) -> Option<String> {
        self.npub.lock().unwrap().clone()
    }
}

/// A box `cloud` in memory for the bookkeeping of the restore.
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

/// A device: its data file, lock, registry and messenger identity.
struct Device {
    core: Core,
    locked: Arc<Locked>,
    registry: Registry,
    identity: FakeIdentity,
    vault_dir: std::path::PathBuf,
    /// The messenger's seam of the post-quantum secret, in a product
    /// that has one.
    pq: Option<Arc<TestPq>>,
    /// The network is gone: the storage of the vault this device opened
    /// answers nothing, as Veydan Cloud with no host reached.
    cut: Arc<AtomicBool>,
    _dir: tempfile::TempDir,
}

/// The storage of the vault as a device reaches it: once `cut`, every
/// request fails on the way as the client of Veydan Cloud says it when no
/// host answered (`storage_cloud::send`).
struct Reached {
    inner: LocalDir,
    cut: Arc<AtomicBool>,
}

impl Reached {
    fn way(&self, what: &str) -> veydan_sync::Result<()> {
        if self.cut.load(Ordering::SeqCst) {
            return Err(veydan_sync::SyncError::Storage(format!(
                "{what}: {} (https://eu-1.example/vault: transport: error sending request)",
                veydan_sync::storage_cloud::NO_HOST_ANSWERED
            )));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl veydan_sync::Storage for Reached {
    async fn list(&self, prefix: &str) -> veydan_sync::Result<Vec<String>> {
        self.way(&format!("list {prefix}"))?;
        self.inner.list(prefix).await
    }
    async fn list_dated(&self, prefix: &str) -> veydan_sync::Result<Option<Vec<(String, u64)>>> {
        self.way(&format!("list {prefix}"))?;
        self.inner.list_dated(prefix).await
    }
    async fn get(&self, key: &str) -> veydan_sync::Result<Option<Vec<u8>>> {
        self.way(&format!("get {key}"))?;
        self.inner.get(key).await
    }
    async fn put(&self, key: &str, data: &[u8]) -> veydan_sync::Result<()> {
        self.way(&format!("put {key}"))?;
        self.inner.put(key, data).await
    }
    async fn delete(&self, key: &str) -> veydan_sync::Result<()> {
        self.way(&format!("delete {key}"))?;
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &str) -> veydan_sync::Result<bool> {
        self.way(&format!("head {key}"))?;
        self.inner.exists(key).await
    }
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> veydan_sync::Result<bool> {
        self.way(&format!("put {key}"))?;
        self.inner.put_if_absent(key, data).await
    }
}

/// The messenger's side of the post-quantum secret, in memory: what this
/// device holds, what the record of the account says, what it was told.
#[derive(Default)]
struct TestPq {
    secret: Mutex<Option<(u32, [u8; 32])>>,
    /// The record of the account on the relays: its generation and the
    /// secret its key comes from.
    record: Mutex<Option<(u32, [u8; 32])>>,
    noted: Mutex<Vec<(u32, Option<String>)>>,
    looked: Mutex<u32>,
    /// No relay answers (S17).
    silent: Mutex<bool>,
    /// What was done to the messenger, in order: the turning on by itself
    /// held back and let go, the key of the account put in, a secret
    /// brought.
    did: Arc<Mutex<Vec<&'static str>>>,
}

/// The hold of [`PqAccount::hold_enabling`]: says when it is let go.
struct Held(Arc<Mutex<Vec<&'static str>>>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("let go");
    }
}

impl TestPq {
    fn of_account(record: Option<(u32, [u8; 32])>) -> Arc<Self> {
        Arc::new(Self { record: Mutex::new(record), ..Self::default() })
    }
    fn state(&self) -> PqHeld {
        let (secret, record) = (*self.secret.lock().unwrap(), *self.record.lock().unwrap());
        match (secret, record) {
            (None, None) => PqHeld::None,
            (None, Some((g, _))) => PqHeld::Unconfirmed { record_generation: g },
            (Some((mine, s)), Some((g, r))) if g > mine || (g == mine && s != r) => {
                PqHeld::Unconfirmed { record_generation: g }
            }
            (Some((generation, secret)), _) => PqHeld::Secret(PqCarried { generation, secret: Zeroizing::new(secret) }),
        }
    }
}

impl PqAccount for TestPq {
    fn account(&self) -> SeamFuture<'_, String> {
        Box::pin(async { Ok(hex(&veydan_recovery::rk::npub_of(&NSEC).unwrap())) })
    }
    fn held(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move { Ok(self.state()) })
    }
    fn look(&self) -> SeamFuture<'_, PqHeld> {
        *self.looked.lock().unwrap() += 1;
        self.held()
    }
    fn fresh(&self) -> SeamFuture<'_, Option<PqHeld>> {
        *self.looked.lock().unwrap() += 1;
        Box::pin(async move {
            match *self.silent.lock().unwrap() {
                true => Ok(None),
                false => Ok(Some(self.state())),
            }
        })
    }
    fn hold_enabling(&self) -> Box<dyn std::any::Any + Send + Sync> {
        self.did.lock().unwrap().push("held");
        Box::new(Held(self.did.clone()))
    }
    fn adopt(&self, pq: PqCarried) -> SeamFuture<'_, PqAdopted> {
        self.did.lock().unwrap().push("secret");
        Box::pin(async move {
            let record = *self.record.lock().unwrap();
            Ok(match record {
                Some((g, _)) if g > pq.generation => PqAdopted::Refused(pq_code::STALE.into()),
                Some((g, r)) if g == pq.generation && r != *pq.secret => PqAdopted::Refused(pq_code::CONFLICT.into()),
                _ => {
                    *self.secret.lock().unwrap() = Some((pq.generation, *pq.secret));
                    PqAdopted::Installed
                }
            })
        })
    }
    fn changes(&self) -> SeamFuture<'_, tokio::sync::mpsc::Receiver<()>> {
        Box::pin(async { Ok(tokio::sync::mpsc::channel(1).1) })
    }
    fn escrow_noted<'a>(&'a self, generation: u32, withheld: Option<&'a str>) -> SeamFuture<'a, ()> {
        self.noted.lock().unwrap().push((generation, withheld.map(str::to_string)));
        Box::pin(async { Ok(()) })
    }
    fn escrow_replaced(&self) -> SeamFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    // It gives no marks: answered as `settled`.
    fn settled_as<'a>(&'a self, _mark: &'a str) -> SeamFuture<'a, bool> {
        self.settled()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Device {
    async fn new(vault_dir: &std::path::Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(
            &dir.path().join(db::DB_FILE),
            &[veydan_core::SCHEMA, veydan_sync_host::SCHEMA, LOCK],
        )
        .await
        .unwrap();
        let lock = Lock::new(pool.clone());
        lock.open_default().await.unwrap();
        let locked = Arc::new(Locked(lock));
        let identity = FakeIdentity {
            lock: locked.clone(),
            npub: Mutex::new(None),
        };
        Self {
            core: Core::new(pool, dir.path().to_owned(), Directory::default()),
            locked,
            registry: Registry::new().finish(&PLAN).unwrap(),
            identity,
            vault_dir: vault_dir.to_owned(),
            pq: None,
            cut: Arc::new(AtomicBool::new(false)),
            _dir: dir,
        }
    }

    /// A device whose messenger keeps the post-quantum secret.
    async fn with_pq(vault_dir: &std::path::Path, pq: &Arc<TestPq>) -> Self {
        Self { pq: Some(pq.clone()), ..Self::new(vault_dir).await }
    }

    fn lock(&self) -> &Lock {
        &self.locked.0
    }

    fn host(&self) -> Host<'_> {
        Host::States(self.locked.as_ref())
    }

    fn engine(&self, vmk: &Vmk, vault_id: &str, device_id: &str) -> Engine {
        Engine::with_key(
            Box::new(LocalDir::new(&self.vault_dir)),
            vmk,
            vault_id,
            device_id,
        )
    }

    async fn key_row(&self) -> Option<Value> {
        let table = self.registry.table_of("password_vault").unwrap();
        veydan_sync_host::rows::read_row(&self.core.db, table, veydan_lock::ROW_ID)
            .await
            .unwrap()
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
        Box::pin(async move { Ok(self.identity.get().is_some()) })
    }
    fn open_vault<'a>(
        &'a self,
        signer: Arc<dyn Signer>,
        sync: &'a SyncKeys,
        pq: Option<&'a PqCarried>,
    ) -> BoxFuture<'a, Result<Taken, CloudError>> {
        Box::pin(async move {
            // Veydan Cloud is the folder of the test, taken as the app takes
            // it: `vault::take` with the signer and the secret that came
            // (fourth review, D1 — a fake that skipped them hid a signer
            // that could not derive). A storage of the user's own is found
            // by what the escrow says of it and must hold this very vault.
            let taken = |engine| Taken { engine, sync: sync.clone(), ancestors: Vec::new(), moves: 0 };
            let Storage::Folder { path } = &sync.storage else {
                let key = pq.map(|pq| veydan_shell::seams::VaultKey {
                    generation: pq.generation,
                    key: veydan_recovery::rk::vault_key(&pq.secret),
                });
                let carried = key.as_ref().map(|key| (signer.as_ref(), key));
                let storage = Box::new(Reached { inner: LocalDir::new(&self.vault_dir), cut: self.cut.clone() });
                let took = veydan_cloud::vault::take(storage, &Vmk(sync.vmk), &sync.vault_id, "device-b", carried).await?;
                return Ok(Taken {
                    engine: took.engine,
                    sync: SyncKeys::cloud(took.vault_id, took.vmk.0),
                    ancestors: took.ancestors,
                    moves: took.moves,
                });
            };
            let engine = Engine::with_key(
                Box::new(Reached { inner: LocalDir::new(path), cut: self.cut.clone() }),
                &Vmk(sync.vmk),
                &sync.vault_id,
                "device-b",
            );
            engine
                .verify_manifest()
                .await
                .map_err(|e| CloudError::new(escrow::words::VAULT_UNREACHABLE, e.to_string()))?;
            Ok(taken(engine))
        })
    }
    fn adopt_vault_key<'a>(
        &'a self,
        engine: &'a Engine,
        sync: &'a SyncKeys,
    ) -> BoxFuture<'a, Result<bool, CloudError>> {
        Box::pin(async move {
            let mut cfg = veydan_sync_host::config::load_config(&self.core.db).await;
            escrow::apply_storage(&mut cfg, &sync.storage);
            cfg.enabled = true;
            veydan_sync_host::config::save_config(&self.core.db, &cfg)
                .await
                .map_err(restore::app_error)?;
            adopt_and_bind(&self.host(), engine, &self.core, &self.registry, &Vmk(sync.vmk))
                .await
                .map_err(restore::app_error)
        })
    }
    fn import_identity<'a>(&'a self, nsec: &'a [u8; 32]) -> BoxFuture<'a, Result<(), CloudError>> {
        Box::pin(async move {
            let hex: String = nsec.iter().map(|b| format!("{b:02x}")).collect();
            if let Some(pq) = &self.pq {
                pq.did.lock().unwrap().push("key");
            }
            self.identity
                .import_nsec(&hex)
                .await
                .map_err(|e| CloudError::new(code::CRYPTO, format!("{e:?}")))
        })
    }
    fn pq(&self) -> Option<Arc<dyn PqAccount>> {
        self.pq.clone().map(|pq| pq as Arc<dyn PqAccount>)
    }
    fn identity_key(&self) -> BoxFuture<'_, Result<Option<String>, CloudError>> {
        Box::pin(async move { Ok(self.identity.get()) })
    }
    fn leave_vault<'a>(&'a self, account: &'a str, keep: bool) -> BoxFuture<'a, Result<(), CloudError>> {
        Box::pin(async move {
            veydan_sync_host::switch::leave_for(&self.host(), &self.core, &self.registry, account, keep)
                .await
                .map(drop)
                .map_err(restore::app_error)
        })
    }
}

/// The account before the loss: device A with a lock behind `FORGOTTEN`
/// and the words of its Recovery Key, its key row in the vault, and the
/// escrow in vstore under `rk` (which is A's key unless `rk` is another).
struct Account {
    vault_dir: tempfile::TempDir,
    vmk: Vmk,
    vault_id: String,
    /// The words of the Recovery Key of A's lock.
    words_of_a: String,
    row_vault_id: String,
    /// A field of Pass encrypted under the key of A's lock, as the vault
    /// carries it: `encrypt_field(key, "row-1", "password", "hunter2")`.
    field_of_a: String,
    objects: Arc<Objects>,
    store: Arc<HttpEscrowStore>,
}

async fn account(with_lock: bool) -> (Account, RecoveryKey, Escrow) {
    let vault_dir = tempfile::tempdir().unwrap();
    let (engine, vmk) = Engine::create(
        Box::new(LocalDir::new(vault_dir.path())),
        "the passphrase of the vault",
        "device-a",
    )
    .await
    .unwrap();
    let vault_id = engine.vault_id().to_string();

    // Device A: its lock, its key row published to the vault.
    let a = Device::new(vault_dir.path()).await;
    let mut words_of_a = String::new();
    let mut lock_key = None;
    let mut row_vault_id = String::new();
    let mut field_of_a = String::new();
    if with_lock {
        words_of_a = a
            .lock()
            .set(Some(FORGOTTEN.into()), None, None, None)
            .await
            .unwrap()
            .unwrap();
        let (key, id) = a.lock().require_open().unwrap();
        lock_key = Some(LockKey {
            vault_id: id.clone(),
            vault_key: *key.to_bytes(),
        });
        field_of_a = veydan_lock::encrypt_field(&key, "row-1", "password", "hunter2").unwrap();
        row_vault_id = id;
        let row = a.key_row().await.unwrap();
        let mut state = LocalState::default();
        engine
            .push(
                &mut state,
                vec![Op {
                    entity_type: "password_vault".into(),
                    entity_id: veydan_lock::ROW_ID.into(),
                    hlc: Hlc {
                        wall_ms: 1_791_012_345_000,
                        counter: 0,
                        device_id: "device-a".into(),
                    },
                    deleted: false,
                    payload: row,
                }],
            )
            .await
            .unwrap();
    }
    a.core.db.close().await;

    // The escrow in vstore.
    let (base, objects) = serve_vstore().await;
    let loopback = Arc::new(Loopback {
        base,
        // No proxy and a deadline: the system proxy, which the features of
        // the workspace turn on, could hold a loopback request forever.
        client: reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap(),
    });
    let identity: Arc<dyn Signer> = Arc::new(MemorySigner::new(Zeroizing::new(NSEC)).unwrap());
    let store = Arc::new(HttpEscrowStore::new(loopback, identity));
    let rk = RecoveryKey::generate().unwrap();
    let escrow = Escrow {
        npub: veydan_recovery::rk::npub_of(&NSEC).unwrap(),
        created_at: 1_791_012_345,
        generation: 1,
        nsec: NSEC,
        sync: SyncKeys::cloud(vault_id.clone(), vmk.0),
        lock: lock_key,
        recovery: RecoveryParams {
            k: 0,
            n: 0,
            generation: 1,
        },
    };
    let sealed = escrow::seal(&rk, &escrow).await.unwrap();
    store
        .put(&rk.escrow_auth().unwrap().escrow_address(), &sealed)
        .await
        .unwrap();
    (
        Account {
            vault_dir,
            vmk,
            vault_id,
            words_of_a,
            row_vault_id,
            field_of_a,
            objects,
            store,
        },
        rk,
        escrow,
    )
}

/// Seals `escrow` under `rk` into vstore, in place of what was there.
async fn reseal(account: &Account, rk: &RecoveryKey, escrow: &Escrow) {
    let sealed = escrow::seal(rk, escrow).await.unwrap();
    account
        .store
        .put(&rk.escrow_auth().unwrap().escrow_address(), &sealed)
        .await
        .unwrap();
}

fn secret() -> NewSecret {
    NewSecret {
        password: NEW_PIN.into(),
        kind: Some("pin".into()),
        hint: None,
        old: false,
    }
}

/// The escrow of the account is sealed under the Recovery Key of A's lock:
/// what `cloud_recovery_key_show_once` leaves behind.
async fn account_under_the_words_of_a() -> (Account, RecoveryKey) {
    let (account, other, escrow) = account(true).await;
    // The escrow under a key nobody holds goes; the one under A's words stays.
    assert!(account
        .store
        .delete(&other.escrow_auth().unwrap().escrow_address())
        .await
        .unwrap());
    let rk = RecoveryKey::from_words(&account.words_of_a).unwrap();
    let sealed = escrow::seal(&rk, &escrow).await.unwrap();
    account
        .store
        .put(&rk.escrow_auth().unwrap().escrow_address(), &sealed)
        .await
        .unwrap();
    (account, rk)
}

// ── The tests ────────────────────────────────────────────────────────────────

/// The six steps in their order: the row of the vault opens with the words
/// and takes the new PIN, the identity goes in last, and the messenger has
/// its key — not `SecretsLocked`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_order_of_the_contract_leaves_the_messenger_with_its_key() {
    let (account, rk) = account_under_the_words_of_a().await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let phases = Mutex::new(Vec::new());
    let progress = |phase: Phase| phases.lock().unwrap().push(phase);

    let restored = restore::restore(
        &b,
        account.store.as_ref(),
        &boxed,
        &rk.words(),
        secret(),
        Vault::Join,
        &escrow::ClassicalAnswers::default(),
        &progress,
    )
    .await
    .expect("the restore");

    assert_eq!(restored.lock, LockOutcome::Kept);
    assert!(restored.vault_joined);
    assert_eq!(restored.npub, veydan_cloud::nip98::hex(&veydan_recovery::rk::npub_of(&NSEC).unwrap()));
    assert_eq!(
        *phases.lock().unwrap(),
        [
            Phase::Reading,
            Phase::Opening,
            Phase::Vault,
            Phase::KeyRow,
            Phase::Lock,
            Phase::Identity,
            Phase::Done
        ]
    );
    // The messenger: its key opens, the identity is the one of the escrow.
    let keys = b.identity.load_keys().await.expect("not SecretsLocked");
    assert_eq!(keys, NSEC);
    // The lock: the row of the vault, open, behind the new PIN, the words kept.
    let row = b.key_row().await.unwrap();
    assert_eq!(row["vault_id"], account.row_vault_id);
    assert_eq!(row["recovery_version"], 2);
    assert_eq!(b.lock().require_open().unwrap().1, account.row_vault_id);
    b.lock().lock();
    assert!(b.lock().unlock(FORGOTTEN).await.is_err());
    assert!(b.lock().unlock(NEW_PIN).await.unwrap());
    b.lock().recovery_check(&rk.words()).await.unwrap();
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    // The device is bound to the vault of the escrow.
    let binding = veydan_sync_host::config::load_binding(&b.core.db).await.unwrap();
    assert_eq!(binding.vault_id, account.vault_id);
    assert_eq!(binding.vmk_b64, account.vmk.to_base64());
    // The box: the words and the state of the escrow as read.
    assert_eq!(escrow::load_rk(&boxed).await.unwrap().unwrap(), rk);
    let state = escrow::load_state(&boxed).await.unwrap().unwrap();
    assert_eq!(state.generation, 1);
    assert_eq!(account.objects.escrow.lock().unwrap().len(), 1);
    b.core.db.close().await;
}

/// The order the contract forbids: `import_nsec` before `adopt_vault_key`
/// makes a key row of this device under the built-in secret; the row of
/// the vault replaces it, its password is unknown, and the messenger's
/// store answers `SecretsLocked`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_identity_before_the_key_row_ends_in_secrets_locked() {
    let (account, _rk) = account_under_the_words_of_a().await;
    let b = Device::new(account.vault_dir.path()).await;
    let hex: String = NSEC.iter().map(|b| format!("{b:02x}")).collect();

    // Step 6 first: the identity makes the local key row (`ensure_key`).
    b.identity.import_nsec(&hex).await.unwrap();
    assert!(b.identity.load_keys().await.is_ok());
    let own = b.key_row().await.unwrap();
    assert_ne!(own["vault_id"], account.row_vault_id);

    // Then step 4: the row of the vault takes its place.
    let engine = b.engine(&account.vmk, &account.vault_id, "device-b");
    let replaced = adopt_and_bind(&b.host(), &engine, &b.core, &b.registry, &account.vmk)
        .await
        .unwrap();
    assert!(replaced);
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id);

    let failure = b.identity.load_keys().await.unwrap_err();
    assert_eq!(failure, IdentityError::SecretsLocked, "the contract names SecretsLocked");
    assert!(b.identity.get().is_some(), "the identity row stands, its key does not");
    b.core.db.close().await;
}

/// «Строка не совпала»: the escrow was sealed under another Recovery Key
/// than the one wrapping the row of the vault (a reissue the escrow did
/// not follow): the lock is set up anew under the words — around the key
/// the escrow carries, so a field of Pass encrypted under it on A still
/// reads on B — the identity and the vault are untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_the_words_do_not_open_gives_way_to_a_lock_set_up_anew() {
    let (account, rk, _escrow) = account(true).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();

    // The words came of the trusted people, one share in a NIP-44 wrap
    // (cloud-recovery.md 8.7): written down with the words.
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers { indexes: vec![2], k: 2 }, &|_| {})
        .await
        .expect("the restore");
    let address = escrow::address_of_key(&rk).unwrap();
    assert_eq!(
        escrow::classical_at(&boxed, &address).await.unwrap().as_deref(),
        Some(escrow::WITHHELD_ANSWERS)
    );

    assert_eq!(restored.lock, LockOutcome::Reinstalled);
    assert_eq!(restored.escrow_refreshed, None, "the command fills it");
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    let row = b.key_row().await.unwrap();
    assert_eq!(row["vault_id"], account.row_vault_id, "the key of the escrow, under its id");
    assert_eq!(row["recovery_version"], 2);
    let (key, id) = b.lock().require_open().unwrap();
    assert_eq!(id, account.row_vault_id);
    assert_eq!(
        veydan_lock::decrypt_field(&key, "row-1", "password", &account.field_of_a).unwrap(),
        "hunter2",
        "what A encrypted under the key still reads"
    );
    b.lock().lock();
    assert!(b.lock().unlock(FORGOTTEN).await.is_err());
    assert!(b.lock().unlock(NEW_PIN).await.unwrap());
    b.lock().recovery_check(&rk.words()).await.unwrap();
    assert_eq!(
        b.lock().recovery_check(&account.words_of_a).await.unwrap_err(),
        veydan_lock::Error::RecoveryInvalid
    );
    let binding = veydan_sync_host::config::load_binding(&b.core.db).await.unwrap();
    assert_eq!(binding.vault_id, account.vault_id);
    b.core.db.close().await;
}

/// §7, the named trigger: `vault_id` of the row the vault brought is not
/// `escrow.lock.vault_id` (A reset its lock after the escrow was written,
/// and the escrow did not follow). The row does not open with the words;
/// the lock is set up anew around the key of the escrow, under its id;
/// the identity survives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_of_another_vault_id_than_the_escrow_gives_way_to_the_key_of_the_escrow() {
    let (account, rk, escrow) = account(true).await;
    let other_key = veydan_lock::SecretKey::random();
    let other_id = "b1c2d3e4-f5a6-4b7c-8d9e-0f1a2b3c4d5e";
    let field_of_other =
        veydan_lock::encrypt_field(&other_key, "row-2", "password", "s3cret").unwrap();
    let mut stale = escrow.clone();
    stale.lock = Some(LockKey {
        vault_id: other_id.into(),
        vault_key: *other_key.to_bytes(),
    });
    reseal(&account, &rk, &stale).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();

    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");

    assert_eq!(restored.lock, LockOutcome::Reinstalled);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    let row = b.key_row().await.unwrap();
    assert_eq!(row["vault_id"], other_id);
    assert_ne!(row["vault_id"], account.row_vault_id);
    let (key, _) = b.lock().require_open().unwrap();
    assert_eq!(
        veydan_lock::decrypt_field(&key, "row-2", "password", &field_of_other).unwrap(),
        "s3cret"
    );
    b.lock().lock();
    assert!(b.lock().unlock(NEW_PIN).await.unwrap());
    b.lock().recovery_check(&rk.words()).await.unwrap();
    assert_eq!(
        veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id,
        account.vault_id
    );
    b.core.db.close().await;
}

/// §7, «чистая установка»: a device that has an identity, a binding or a
/// lock is refused before vstore is asked, and nothing of it changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_that_is_not_clean_is_refused_before_anything_is_touched() {
    let (account, rk) = account_under_the_words_of_a().await;
    let hex: String = NSEC.iter().map(|b| format!("{b:02x}")).collect();
    let gets = || {
        account
            .objects
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "GET")
            .count()
    };

    // An identity of the messenger.
    let b = Device::new(account.vault_dir.path()).await;
    b.identity.import_nsec(&hex).await.unwrap();
    let own = b.key_row().await.unwrap();
    let boxed = MemoryBox::default();
    let e = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, code::IDENTITY_EXISTS);
    assert_eq!(b.key_row().await.unwrap(), own);
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    assert!(escrow::load_rk(&boxed).await.unwrap().is_none());
    b.core.db.close().await;

    // A binding to a vault.
    let c = Device::new(account.vault_dir.path()).await;
    veydan_sync_host::config::save_binding(
        &c.core.db,
        &veydan_sync_host::config::VaultBinding {
            vault_id: "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c".into(),
            vmk_b64: account.vmk.to_base64(),
        },
    )
    .await
    .unwrap();
    let e = restore::restore(&c, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::NOT_CLEAN);
    assert_eq!(
        veydan_sync_host::config::load_binding(&c.core.db).await.unwrap().vault_id,
        "3f2a9c1e-5b7d-4e8a-9c0b-1d2e3f4a5b6c"
    );
    c.core.db.close().await;

    // A lock of its own.
    let d = Device::new(account.vault_dir.path()).await;
    d.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    let own = d.key_row().await.unwrap();
    let e = restore::restore(&d, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::NOT_CLEAN);
    assert_eq!(d.key_row().await.unwrap(), own);
    assert!(d.lock().unlock("1234").await.unwrap());
    d.core.db.close().await;

    // No lock, and a secret kept under an earlier key of the vault, which
    // waits for the PIN the device had (a row without a lock took the
    // place of its own while it was closed): the lock of a restore would
    // put the key of the account there and empty the boxes, the secret
    // unread. Refused, the secret and the key that waits untouched.
    let e = Device::new(account.vault_dir.path()).await;
    e.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    e.lock().secret_box("messenger").put("group.key", b"never read since").await.unwrap();
    let donor = Device::new(account.vault_dir.path()).await;
    donor.lock().secret_box("x").put("k", b"v").await.unwrap();
    let theirs = veydan_lock::key_id(&donor.core.db).await.unwrap().unwrap();
    donor.core.db.close().await;
    e.lock().lock();
    e.lock().keep_replaced_key(Some(&theirs)).await.unwrap();
    let mut conn = e.core.db.acquire().await.unwrap();
    let donor_path = donor._dir.path().join(db::DB_FILE).display().to_string();
    sqlx::query("ATTACH DATABASE ? AS donor").bind(donor_path).execute(&mut *conn).await.unwrap();
    sqlx::query("DELETE FROM main.password_vault").execute(&mut *conn).await.unwrap();
    sqlx::query("INSERT INTO main.password_vault SELECT * FROM donor.password_vault").execute(&mut *conn).await.unwrap();
    sqlx::query("DETACH DATABASE donor").execute(&mut *conn).await.unwrap();
    drop(conn);
    e.lock().open_default().await.unwrap();
    assert!(!e.lock().enabled().await, "the device shows no lock");
    assert_eq!(e.lock().closed_keys().await.unwrap(), 1);
    let own = e.key_row().await.unwrap();
    let refused = restore::restore(&e, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(refused.code, escrow::words::NOT_CLEAN);
    assert_eq!(e.key_row().await.unwrap(), own);
    assert_eq!(e.lock().closed_keys().await.unwrap(), 1);
    // The data file does not answer the question (review round 3, m5): the
    // refusal is of the storage, to try again — not «not clean», which
    // sends the person to a clean install. And a list of earlier keys that
    // does not read is not a device to write over.
    sqlx::query("ALTER TABLE lock_secrets RENAME TO lock_secrets_away").execute(&e.core.db).await.unwrap();
    let busy = restore::restore(&e, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(busy.code, code::STORAGE);
    assert!(!busy.message.contains("clean install"), "{}", busy.message);
    sqlx::query("ALTER TABLE lock_secrets_away RENAME TO lock_secrets").execute(&e.core.db).await.unwrap();
    let kept: String = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'vault_replaced_keys'").fetch_one(&e.core.db).await.unwrap();
    sqlx::query("UPDATE app_settings SET value = '[{' WHERE key = 'vault_replaced_keys'").execute(&e.core.db).await.unwrap();
    let unjudged = restore::restore(&e, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(unjudged.code, escrow::words::NOT_CLEAN);
    sqlx::query("UPDATE app_settings SET value = ? WHERE key = 'vault_replaced_keys'").bind(kept).execute(&e.core.db).await.unwrap();
    assert_eq!(e.key_row().await.unwrap(), own);
    assert_eq!(e.lock().open_replaced_keys("1234").await.unwrap(), 0);
    assert_eq!(
        e.lock().secret_box("messenger").get("group.key").await.unwrap().unwrap().as_slice(),
        b"never read since"
    );
    assert_eq!(gets(), 0, "vstore was never asked");
    e.core.db.close().await;
}

/// `lock: null` and no key row in the vault: the install goes on without a
/// lock, the nsec under the built-in secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_without_a_lock_is_restored_without_one() {
    let (account, rk, escrow) = account(false).await;
    assert!(escrow.lock.is_none());
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();

    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");

    assert_eq!(restored.lock, LockOutcome::NoLock);
    assert!(!b.lock().enabled().await);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    b.core.db.close().await;
}

/// Wrong words, and words of another account: the store says what vstore
/// says, nothing is written on the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_that_are_not_a_key_or_know_no_escrow_change_nothing() {
    let (account, _rk, _escrow) = account(true).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();

    let e = restore::restore(&b, account.store.as_ref(), &boxed, "abandon abandon", secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::BAD_WORDS);
    let other = RecoveryKey::generate().unwrap();
    let e = restore::restore(&b, account.store.as_ref(), &boxed, &other.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::NOT_FOUND);
    assert!(b.key_row().await.is_none());
    assert!(b.identity.get().is_none());
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    let gets = account
        .objects
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "GET")
        .count();
    assert_eq!(gets, 1, "words that are no key ask the server nothing");
    b.core.db.close().await;
}

/// N4 of the second re-review: words put together by trusted people for
/// the request of one account that open an escrow of another account — a
/// forger's, under a key he split himself — are refused right after the
/// escrow is opened, before anything is written; the peek says the same.
/// For the account asked for, the same words restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_escrow_of_another_account_than_the_request_is_refused() {
    let (account, rk, escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let asked = [0x5a; 32];
    assert_ne!(escrow.npub, asked);

    let e = restore::peek_for(&b, account.store.as_ref(), &rk.words(), Some(&asked)).await.err().unwrap();
    assert_eq!(e.code, escrow::words::OTHER_ACCOUNT);
    let e = restore::restore_for(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), Some(&asked), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::OTHER_ACCOUNT);
    assert!(b.key_row().await.is_none());
    assert!(b.identity.get().is_none());
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());

    restore::peek_for(&b, account.store.as_ref(), &rk.words(), Some(&escrow.npub)).await.expect("peeked");
    let woken = veydan_cloud::vault::signer_changes();
    let restored = restore::restore_for(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), Some(&escrow.npub), &|_| {})
        .await
        .expect("restored");
    assert_eq!(restored.npub, hex(&escrow.npub));
    // The identity was put in place with no word of the messenger: the
    // module wakes the look of the vault and the course of a re-creation
    // itself (row 116 of §11 of internal/pq-plan.md).
    assert!(veydan_cloud::vault::signer_changes() > woken, "the watchers of the vault are woken");
    b.core.db.close().await;
}

/// Third review, 1 and 2: what a forger keeps under the words of a key he
/// split himself — bytes that do not open, or an escrow sealed with other
/// parameters of the key derivation than the production ones (up to 1 GiB
/// times 16 within the ceilings) — is refused for a request's words before
/// any derivation runs, with a word that says «not this key», and nothing is
/// written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_forger_keeps_under_his_words_is_not_the_key() {
    let (account, _rk, escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let asked = escrow.npub;

    let forger = RecoveryKey::generate().unwrap();
    let address = forger.escrow_auth().unwrap().escrow_address();
    account.store.put(&address, &[0x01; 4096]).await.unwrap();
    let e = restore::peek_for(&b, account.store.as_ref(), &forger.words(), Some(&asked)).await.err().unwrap();
    assert_eq!(e.code, escrow::words::ESCROW_INVALID);
    let e = restore::restore_for(&b, account.store.as_ref(), &boxed, &forger.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), Some(&asked), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::ESCROW_INVALID);

    // Other parameters: refused by the header, before the derivation, even
    // for the very account asked for.
    let params = veydan_recovery::KdfParams { memory_kib: 8 * 1024, iterations: 1, parallelism: 1 };
    let heavy = veydan_recovery::escrow::seal_with(&forger, &escrow, &params, [7; 16], [9; 24]).unwrap();
    account.store.put(&address, &heavy).await.unwrap();
    let e = restore::peek_for(&b, account.store.as_ref(), &forger.words(), Some(&asked)).await.err().unwrap();
    assert_eq!(e.code, escrow::words::ESCROW_INVALID, "{}", e.message);
    let e = restore::restore_for(&b, account.store.as_ref(), &boxed, &forger.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), Some(&asked), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::ESCROW_INVALID, "{}", e.message);
    assert!(b.key_row().await.is_none());
    assert!(b.identity.get().is_none());
    // Typed words are not a request's: the same object opens as before.
    restore::peek(&b, account.store.as_ref(), &forger.words()).await.expect("typed words open it");
    b.core.db.close().await;
}

/// The account as [`account`] makes it, with the escrow under the words of
/// A's lock naming `storage` as where the vault lives.
async fn account_in(storage: impl FnOnce(&Account) -> Storage) -> (Account, RecoveryKey) {
    let (account, other, mut escrow) = account(true).await;
    assert!(account
        .store
        .delete(&other.escrow_auth().unwrap().escrow_address())
        .await
        .unwrap());
    let rk = RecoveryKey::from_words(&account.words_of_a).unwrap();
    escrow.sync.storage = storage(&account);
    reseal(&account, &rk, &escrow).await;
    (account, rk)
}

fn folder_of(account: &Account) -> Storage {
    Storage::Folder {
        path: account.vault_dir.path().to_string_lossy().into_owned(),
    }
}

/// §4: the vault lives in a storage of the user's own. The escrow names it
/// with its access, the restored device finds the vault there — not on
/// Veydan Cloud — and its settings of sync are the ones the account had.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_of_the_user_is_set_up_as_the_escrow_names_it() {
    let (account, rk) = account_in(folder_of).await;
    // Veydan Cloud of this device holds nothing of the account.
    let nothing = tempfile::tempdir().unwrap();
    let b = Device::new(nothing.path()).await;
    let boxed = MemoryBox::default();

    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");

    assert_eq!(restored.lock, LockOutcome::Kept);
    assert!(restored.vault_joined);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    let cfg = veydan_sync_host::config::load_config(&b.core.db).await;
    assert!(cfg.enabled);
    assert_eq!(cfg.backend, "folder");
    assert_eq!(std::path::Path::new(&cfg.folder_path), account.vault_dir.path());
    assert_eq!(
        veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id,
        account.vault_id
    );
    b.core.db.close().await;
}

/// §7: a storage that is not within reach of the device — a folder of
/// another computer — is said before anything is written, and the person
/// may restore without it: the identity comes back, and the lock is set up
/// around the key of the escrow, the one the row in the vault wraps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_out_of_reach_is_said_and_the_restore_goes_on_without_it() {
    let (account, rk) = account_in(|_| Storage::Folder {
        path: "/no/such/folder/of/another/computer".into(),
    })
    .await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();

    let e = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::VAULT_UNREACHABLE);
    assert!(b.key_row().await.is_none());
    assert!(b.identity.get().is_none());
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    assert!(escrow::load_rk(&boxed).await.unwrap().is_none());

    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Skip, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore without the vault");
    assert_eq!(restored.lock, LockOutcome::Reinstalled);
    assert!(!restored.vault_joined);
    assert_eq!(b.identity.load_keys().await.expect("not SecretsLocked"), NSEC);
    // The lock of the account: its key, behind the new PIN and the words.
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    let (key, _) = b.lock().require_open().unwrap();
    assert_eq!(
        veydan_lock::decrypt_field(&key, "row-1", "password", &account.field_of_a).unwrap(),
        "hunter2"
    );
    b.lock().lock();
    assert!(b.lock().unlock(NEW_PIN).await.unwrap());
    b.lock().recovery_check(&rk.words()).await.unwrap();
    // No vault was joined, and the settings of sync were not touched.
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    assert!(!veydan_sync_host::config::load_config(&b.core.db).await.enabled);
    assert_eq!(escrow::load_rk(&boxed).await.unwrap().unwrap(), rk);
    b.core.db.close().await;
}

/// An account without a lock restored without its vault stays without one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_without_a_lock_restored_without_its_vault_has_no_lock() {
    let (account, rk, _escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();

    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Skip, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore without the vault");
    assert_eq!(restored.lock, LockOutcome::NoLock);
    assert!(!restored.vault_joined);
    assert!(!b.lock().enabled().await);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    b.core.db.close().await;
}

/// Every object of a storage on disk with its bytes.
fn files_of(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.insert(path.strip_prefix(root).unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// §7, «Хранилища из escrow нет в облаке аккаунта»: the storage of the
/// account on Veydan Cloud answers and holds another vault than the escrow
/// names — the escrow was written on a device bound elsewhere — or none.
/// The restore does not stop and asks nothing: the identity and the lock
/// around the key of the escrow come back, nothing is written into the
/// storage, and the device is bound to nothing. It joins what the storage
/// holds as a fresh sign-in does; the binding writes the escrow again under
/// the same words, naming the vault joined.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vault_the_storage_does_not_hold_leaves_the_account_restored_to_join_what_it_holds() {
    let (account, rk) = account_under_the_words_of_a().await;
    let other = tempfile::tempdir().unwrap();
    const THERE: &str = "the passphrase of the vault there";
    let (engine, other_vmk) = Engine::create(Box::new(LocalDir::new(other.path())), THERE, "device-c").await.unwrap();
    let other_id = engine.vault_id().to_string();
    drop(engine);
    let empty = tempfile::tempdir().unwrap();
    let address = rk.escrow_auth().unwrap().escrow_address();
    let escrow_before = account.objects.escrow.lock().unwrap().get(&address).cloned();

    // The empty storage first: the join in the other writes the escrow anew.
    for cloud in [empty.path(), other.path()] {
        let before = files_of(cloud);
        let b = Device::new(cloud).await;
        let boxed = MemoryBox::default();
        let phases = Mutex::new(Vec::new());
        let progress = |phase: Phase| phases.lock().unwrap().push(phase);

        let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &progress)
            .await
            .expect("the restore goes on");

        assert!(restored.vault_absent && !restored.vault_joined, "{cloud:?}");
        assert_eq!(restored.lock, LockOutcome::Reinstalled);
        assert_eq!(
            *phases.lock().unwrap(),
            [Phase::Reading, Phase::Opening, Phase::Vault, Phase::Lock, Phase::Identity, Phase::Done]
        );
        assert_eq!(b.identity.load_keys().await.expect("not SecretsLocked"), NSEC);
        // The lock of the account, as the escrow says: its key, the new PIN, the words.
        assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id);
        b.lock().lock();
        assert!(b.lock().unlock(NEW_PIN).await.unwrap());
        b.lock().recovery_check(&rk.words()).await.unwrap();
        assert_eq!(escrow::load_rk(&boxed).await.unwrap().unwrap(), rk);
        // Bound to nothing, nothing left pending, the storage as it was.
        assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
        assert!(veydan_core::settings::get(&b.core.db, restore::RESTORE_PENDING).await.is_none());
        assert!(!veydan_sync_host::config::load_config(&b.core.db).await.enabled);
        assert_eq!(files_of(cloud), before, "nothing written into the storage");
        assert_eq!(account.objects.escrow.lock().unwrap().get(&address).cloned(), escrow_before, "the escrow as it was");
        // A restore again is refused as on any device with an identity.
        let again = restore::restore(&b, account.store.as_ref(), &MemoryBox::default(), &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
            .await
            .err()
            .unwrap();
        assert_eq!(again.code, code::IDENTITY_EXISTS);
        if cloud != other.path() {
            b.core.db.close().await;
            continue;
        }

        // The vault the storage holds, joined as a fresh sign-in joins it
        // (here a folder and its passphrase stand for Veydan Cloud and the
        // identity): the key row of this device stays, the device is bound.
        let mut cfg = veydan_sync_host::config::load_config(&b.core.db).await;
        cfg.backend = "folder".into();
        cfg.folder_path = other.path().to_string_lossy().into_owned();
        cfg.enabled = true;
        veydan_sync_host::config::save_config(&b.core.db, &cfg).await.unwrap();
        let opener = veydan_sync_host::config::VaultOpener::Typed(Zeroizing::new(THERE.into()));
        veydan_sync_host::join::join_with(&b.host(), &b.core, &b.registry, &opener).await.expect("joined");
        assert_eq!(veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id, other_id);

        // The binding writes the escrow again (`watch`): under the same
        // words, naming the vault joined, its key and where it lives.
        let signer = MemorySigner::new(Zeroizing::new(NSEC)).unwrap();
        let sources = escrow::Sources { lock: b.lock(), db: &b.core.db, signer: &signer, pq: None, api: None, notes: None };
        assert!(escrow::refresh(&sources, account.store.as_ref(), &boxed, false).await.expect("written"));
        let written = escrow::open(&rk, account.store.get(&rk.escrow_auth().unwrap()).await.unwrap()).await.unwrap();
        assert_eq!((written.sync.vault_id.as_str(), written.sync.vmk), (other_id.as_str(), other_vmk.0));
        assert_eq!(written.lock.as_ref().map(|l| l.vault_id.as_str()), Some(account.row_vault_id.as_str()));
        b.core.db.close().await;
    }
}

/// §6, step 4: a linked device enters the vault the old one sent along in
/// the order of §7 — storage set up, key row adopted, lock opened with the
/// secret of the old device — and only then takes the identity. A wrong
/// secret leaves the vault joined, and the next try goes to the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_device_enters_the_vault_with_the_secret_of_the_lock() {
    let (account, _rk, _escrow) = account(true).await;
    let nothing = tempfile::tempdir().unwrap();
    let b = Device::new(nothing.path()).await;
    let nsec = Zeroizing::new(NSEC);
    let sync = SyncKeys {
        vault_id: account.vault_id.clone(),
        vmk: account.vmk.0,
        storage: folder_of(&account),
    };

    for wrong in [Some("0000"), None] {
        let e = restore::enter(&b, &nsec, &sync, None, wrong).await.err().unwrap();
        assert_eq!(e.code, code::WRONG_PASSWORD, "{wrong:?}");
        assert!(b.identity.get().is_none());
    }
    assert_eq!(
        veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id,
        account.vault_id
    );

    restore::enter(&b, &nsec, &sync, None, Some(FORGOTTEN)).await.expect("the entry");
    b.import_identity(&NSEC).await.expect("the identity");
    assert_eq!(b.identity.load_keys().await.expect("not SecretsLocked"), NSEC);
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    let cfg = veydan_sync_host::config::load_config(&b.core.db).await;
    assert!(cfg.enabled);
    assert_eq!(cfg.backend, "folder");

    // A device bound to another vault is not the place of this account.
    let mut other = sync.clone();
    other.vault_id = "another-vault".into();
    let e = restore::enter(&b, &nsec, &other, None, Some(FORGOTTEN)).await.err().unwrap();
    assert_eq!(e.code, escrow::words::NOT_CLEAN);
    b.core.db.close().await;
}

/// A storage the linked device cannot reach leaves it as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_device_that_cannot_reach_the_storage_is_left_clean() {
    let (account, _rk, _escrow) = account(true).await;
    let b = Device::new(account.vault_dir.path()).await;
    let sync = SyncKeys {
        vault_id: account.vault_id.clone(),
        vmk: account.vmk.0,
        storage: Storage::Folder {
            path: "/no/such/folder/of/another/computer".into(),
        },
    };
    let e = restore::enter(&b, &Zeroizing::new(NSEC), &sync, None, Some(FORGOTTEN))
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::VAULT_UNREACHABLE);
    assert!(b.key_row().await.is_none());
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    b.core.db.close().await;
}

// ── A device whose key was removed (platform-spec 9.9, QA 2026-12-10) ──────

/// The vault of the account before on such a device.
const BEFORE: &str = "0b7e1f2a-3c4d-4e5f-8a9b-0c1d2e3f4a5b";
/// The account before, whose key was removed here.
const OTHER: &str = "aa00000000000000000000000000000000000000000000000000000000000000";

/// The state a removal of the key leaves on Veydan Cloud: no identity, the
/// device bound to the vault of the account before, its record `record`;
/// a label synced with that vault and one made here since.
async fn bound_before(d: &Device, vmk: &Vmk, record: Option<&str>) {
    let db = &d.core.db;
    let mut cfg = veydan_sync_host::config::load_config(db).await;
    cfg.backend = veydan_sync_host::config::CLOUD_BACKEND.into();
    cfg.enabled = true;
    veydan_sync_host::config::save_config(db, &cfg).await.unwrap();
    veydan_sync_host::config::save_binding(
        db,
        &veydan_sync_host::config::VaultBinding { vault_id: BEFORE.into(), vmk_b64: vmk.to_base64() },
    )
    .await
    .unwrap();
    if let Some(record) = record {
        veydan_core::settings::set(db, veydan_sync_host::config::VAULT_ACCOUNT_KEY, record).await.unwrap();
    }
    for id in ["synced", "since"] {
        sqlx::query("INSERT INTO labels (key, kind, id, name) VALUES (?, 'tag', ?, ?)")
            .bind(format!("tag:{id}"))
            .bind(id)
            .bind(id)
            .execute(db)
            .await
            .unwrap();
    }
    let table = d.registry.table_of("label").unwrap();
    let rows = veydan_sync_host::rows::read_rows(db, table).await.unwrap();
    let (id, payload) = rows.iter().find(|(id, _)| id.ends_with("synced")).unwrap();
    veydan_sync_host::state::save_row_state(
        db,
        &veydan_sync_host::state::RowSyncState {
            entity: "label".into(),
            id: id.clone(),
            head_hlc: None,
            synced_hash: veydan_sync::sha256_hex(payload.to_string().as_bytes()),
            deleted: false,
        },
    )
    .await
    .unwrap();
}

/// The labels on a device, by their ids.
async fn labels(d: &Device) -> Vec<String> {
    let mut ids: Vec<String> = sqlx::query_scalar("SELECT id FROM labels WHERE kind = 'tag'").fetch_all(&d.core.db).await.unwrap();
    ids.sort();
    ids
}

/// The words of another account on a device whose key was removed: the
/// vault of the account before is left as a switch leaves it — everything
/// of it goes from the device, what was made here since too (the owner,
/// 2026-12-10) — and the restore enters the vault of the words; not «not
/// clean» (F12).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_words_of_another_account_restore_a_device_whose_key_was_removed() {
    let (account, rk, _escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    bound_before(&b, &account.vmk, Some(OTHER)).await;
    let boxed = MemoryBox::default();
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("restored");
    assert!(restored.vault_joined);
    assert_eq!(veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id, account.vault_id);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    assert!(labels(&b).await.is_empty());
    // The read of the escrow was this device's: the card vstore sends of
    // it warns the other devices, not this one (F6).
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let card = veydan_shell::seams::Card {
        id: "card-read".into(),
        t: veydan_cloud::cancel::CARD_ESCROW_READ.into(),
        fields: serde_json::json!({ "at": now + 60 }).as_object().cloned().unwrap(),
        at: now + 60,
    };
    assert!(veydan_cloud::cancel::alert_of(&card).unwrap().own);
    assert!(veydan_core::settings::get(&b.core.db, veydan_sync_host::switch::SWITCH_KEY).await.is_none());
    b.core.db.close().await;

    // No record of whose the binding is (a build before it): the device
    // cannot tell, and everything goes as at a switch; the binding recorded
    // as this very account's keeps everything.
    let own = veydan_cloud::nip98::hex(&veydan_recovery::rk::npub_of(&NSEC).unwrap());
    for (record, kept) in [(None, false), (Some(own.as_str()), true)] {
        let c = Device::new(account.vault_dir.path()).await;
        bound_before(&c, &account.vmk, record).await;
        restore::restore(&c, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
            .await
            .expect("restored");
        assert_eq!(veydan_sync_host::config::load_binding(&c.core.db).await.unwrap().vault_id, account.vault_id);
        assert_eq!(labels(&c).await.len(), if kept { 2 } else { 0 }, "record {record:?}");
        c.core.db.close().await;
    }

    // The lock of the account before in place (C-1): closed, the restore
    // says `locked` and nothing is touched — the person unlocks and tries
    // again —; open, it goes with the vault and the restore goes on.
    let d = Device::new(account.vault_dir.path()).await;
    bound_before(&d, &account.vmk, Some(OTHER)).await;
    d.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    let row_before = d.key_row().await.unwrap();
    d.lock().lock();
    let e = restore::restore(&d, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, code::LOCKED, "{}", e.message);
    assert_eq!(veydan_sync_host::config::load_binding(&d.core.db).await.unwrap().vault_id, BEFORE);
    assert_eq!(labels(&d).await, ["since", "synced"]);
    assert_eq!(d.key_row().await.unwrap(), row_before);
    assert!(veydan_core::settings::get(&d.core.db, veydan_sync_host::switch::SWITCH_KEY).await.is_none());
    assert!(d.lock().unlock("1234").await.unwrap());
    restore::restore(&d, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("restored once unlocked");
    assert_eq!(veydan_sync_host::config::load_binding(&d.core.db).await.unwrap().vault_id, account.vault_id);
    assert!(labels(&d).await.is_empty());
    assert_ne!(d.key_row().await.unwrap()["vault_id"], row_before["vault_id"], "the key row of the lock before is gone");
    assert!(!d.lock().enabled().await, "the account of the words has no lock, and the lock before is gone");
    assert_eq!(d.identity.load_keys().await.unwrap(), NSEC);
    d.core.db.close().await;

    // No record of whose the binding is: the device cannot tell, and the
    // lock goes as at a switch; without a lock and without its words alike.
    let f = Device::new(account.vault_dir.path()).await;
    bound_before(&f, &account.vmk, None).await;
    f.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    restore::restore(&f, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Skip, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("restored without the vault");
    assert!(veydan_sync_host::config::load_binding(&f.core.db).await.is_none());
    assert!(labels(&f).await.is_empty());
    assert!(!f.lock().enabled().await);
    f.core.db.close().await;

    // The lock of the very account of the words, kept with what it holds:
    // not clean, as before; and so is a storage of the person's own.
    let g = Device::new(account.vault_dir.path()).await;
    bound_before(&g, &account.vmk, Some(own.as_str())).await;
    g.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    let e = restore::restore(&g, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::NOT_CLEAN);
    assert_eq!(labels(&g).await, ["since", "synced"]);
    assert!(g.lock().enabled().await);
    g.core.db.close().await;
    let h = Device::new(account.vault_dir.path()).await;
    bound_before(&h, &account.vmk, Some(OTHER)).await;
    veydan_core::settings::set(&h.core.db, "sync_backend", "folder").await.unwrap();
    h.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    let e = restore::restore(&h, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::NOT_CLEAN);
    assert_eq!(veydan_sync_host::config::load_binding(&h.core.db).await.unwrap().vault_id, BEFORE);
    assert_eq!(labels(&h).await, ["since", "synced"]);
    h.core.db.close().await;
}

/// The key of the box `cloud` that says whose its Recovery Key is.
const HOLDER: &str = "lock.holder";

/// The Recovery Key of another account kept in the box `cloud` of a device
/// (a device bound to no vault, which no switch went through): the restore
/// takes it and all of that account the box keeps before the words of the
/// account that comes are written (D5; QA 2026-12-10, SW-1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_forgets_the_recovery_key_of_another_account() {
    let (account, rk, _escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let theirs = RecoveryKey::generate().unwrap();
    escrow::save_rk(&boxed, &theirs, 7).await.unwrap();
    // Whose the key is, as the box keeps it (`second_wrap::KEY_HOLDER`).
    let holder = serde_json::json!({ "npub": OTHER, "address": theirs.escrow_auth().unwrap().escrow_address() });
    boxed.put(HOLDER, holder.to_string().as_bytes()).await.unwrap();
    escrow::note_top(&boxed, 9).await.unwrap();
    b.lock().secret_box(veydan_cloud::trustee::BOX_SHARES).put("share-of-a-friend", b"given to the account before").await.unwrap();
    restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("restored");
    assert_eq!(escrow::load_rk(&boxed).await.unwrap().unwrap().words(), rk.words());
    let own = veydan_cloud::nip98::hex(&veydan_recovery::rk::npub_of(&NSEC).unwrap());
    let held: Value = serde_json::from_slice(&boxed.get(HOLDER).await.unwrap().unwrap()).unwrap();
    assert_eq!(held["npub"], own.as_str());
    assert_eq!(boxed.get(escrow::KEY_TOP).await.unwrap().unwrap().as_slice(), b"1", "the generation dealt is the escrow's, not the account before's");
    assert!(b.lock().secret_box(veydan_cloud::trustee::BOX_SHARES).names().await.unwrap().is_empty());
    b.core.db.close().await;
}

/// The same on a link: the account that comes enters its vault on a device
/// whose key was removed (F12), in place of «could not link the devices».
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_of_another_account_enters_on_a_device_whose_key_was_removed() {
    let (account, _rk, _escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    bound_before(&b, &account.vmk, Some(OTHER)).await;
    let sync = SyncKeys::cloud(account.vault_id.clone(), account.vmk.0);
    restore::enter(&b, &Zeroizing::new(NSEC), &sync, None, None).await.expect("entered");
    assert_eq!(veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id, account.vault_id);
    assert!(labels(&b).await.is_empty(), "nothing of the account before, what was made since included");
    b.core.db.close().await;

    // With the lock of the account before (C-1): closed, `locked` and
    // nothing touched; open, it goes with the vault and the link enters.
    let c = Device::new(account.vault_dir.path()).await;
    bound_before(&c, &account.vmk, Some(OTHER)).await;
    c.lock().set(Some("1234".into()), None, Some("pin".into()), None).await.unwrap();
    c.lock().lock();
    let e = restore::enter(&c, &Zeroizing::new(NSEC), &sync, None, None).await.err().unwrap();
    assert_eq!(e.code, code::LOCKED, "{}", e.message);
    assert_eq!(veydan_sync_host::config::load_binding(&c.core.db).await.unwrap().vault_id, BEFORE);
    assert_eq!(labels(&c).await, ["since", "synced"]);
    assert!(c.lock().unlock("1234").await.unwrap());
    restore::enter(&c, &Zeroizing::new(NSEC), &sync, None, None).await.expect("entered once unlocked");
    assert_eq!(veydan_sync_host::config::load_binding(&c.core.db).await.unwrap().vault_id, account.vault_id);
    assert!(labels(&c).await.is_empty());
    assert!(!c.lock().enabled().await);
    c.core.db.close().await;
}

/// A key typed, then confirmed by a link (F16): the identity on the device
/// is the one that comes, and the vault sent is entered as on a new device
/// — the lock of the account with it, opened by its secret, and the
/// identity readable after. Another identity keeps the device as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_with_the_key_of_the_link_enters_the_vault_it_sent() {
    let (account, _rk, _escrow) = account(true).await;
    let nsec = Zeroizing::new(NSEC);
    let sync = SyncKeys::cloud(account.vault_id.clone(), account.vmk.0);
    let hex: String = NSEC.iter().map(|b| format!("{b:02x}")).collect();

    let b = Device::new(account.vault_dir.path()).await;
    b.identity.import_nsec(&hex).await.unwrap();
    let e = restore::enter(&b, &nsec, &sync, None, None).await.err().unwrap();
    assert_eq!(e.code, code::WRONG_PASSWORD, "the lock of the account came with the vault");
    assert_eq!(veydan_sync_host::config::load_binding(&b.core.db).await.unwrap().vault_id, account.vault_id);
    restore::enter(&b, &nsec, &sync, None, Some(FORGOTTEN)).await.expect("entered");
    assert_eq!(b.key_row().await.unwrap()["vault_id"], account.row_vault_id);
    assert_eq!(b.identity.load_keys().await.expect("not SecretsLocked"), NSEC);
    b.core.db.close().await;

    // Another identity: `identity_exists`, nothing touched.
    let c = Device::new(account.vault_dir.path()).await;
    c.identity.import_nsec(&"07".repeat(32)).await.unwrap();
    let own = c.key_row().await.unwrap();
    let e = restore::enter(&c, &nsec, &sync, None, Some(FORGOTTEN)).await.err().unwrap();
    assert_eq!(e.code, code::IDENTITY_EXISTS);
    assert!(veydan_sync_host::config::load_binding(&c.core.db).await.is_none());
    assert_eq!(c.key_row().await.unwrap(), own);
    c.core.db.close().await;
}

/// No secret, an old one, or a new one: the secret of the lock as the
/// person gives it (§7, 2026-10-19).
fn given(password: &str, old: bool) -> NewSecret {
    NewSecret { password: password.into(), kind: Some("pin".into()), hint: None, old }
}

/// The look before the secret is asked says whether the account has a
/// lock, and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_look_says_whether_the_account_has_a_lock_and_writes_nothing() {
    let (locked, locked_rk) = account_under_the_words_of_a().await;
    let b = Device::new(locked.vault_dir.path()).await;
    let peeked = restore::peek(&b, locked.store.as_ref(), &locked_rk.words()).await.expect("the look");
    assert!(peeked.lock);
    assert!(b.key_row().await.is_none());
    assert!(b.identity.get().is_none());
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    b.core.db.close().await;

    let (plain, plain_rk, _escrow) = account(false).await;
    let c = Device::new(plain.vault_dir.path()).await;
    assert!(!restore::peek(&c, plain.store.as_ref(), &plain_rk.words()).await.expect("the look").lock);
    c.core.db.close().await;
}

/// An account without a lock is restored with no secret at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_without_a_lock_needs_no_secret() {
    let (account, rk, _escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    let restored = restore::restore(&b, account.store.as_ref(), &MemoryBox::default(), &rk.words(), given("", false), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::NoLock);
    assert!(!b.lock().enabled().await);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    b.core.db.close().await;
}

/// An account with a lock and no secret given: said before anything is
/// written, the device stays clean.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_with_a_lock_and_no_secret_is_told_before_anything_is_written() {
    let (account, rk) = account_under_the_words_of_a().await;
    let b = Device::new(account.vault_dir.path()).await;
    let e = restore::restore(&b, account.store.as_ref(), &MemoryBox::default(), &rk.words(), given("", false), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, escrow::words::LOCK_SECRET_NEEDED);
    assert!(b.key_row().await.is_none());
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_none());
    assert!(b.identity.get().is_none());
    b.core.db.close().await;
}

/// The secret the person remembers opens the row of the vault and stays the
/// secret; a wrong one is said, and the next try with the same words carries
/// on from the lock (the device is bound already, not refused as unclean).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_secret_remembered_opens_the_lock_and_a_wrong_one_is_tried_again() {
    let (account, rk) = account_under_the_words_of_a().await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let e = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given("not it", true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, code::WRONG_PASSWORD);
    assert!(b.identity.get().is_none(), "nothing of the identity before the lock is open");
    assert!(veydan_sync_host::config::load_binding(&b.core.db).await.is_some());

    // The look of the next try still sees the lock, and the device is not refused.
    assert!(restore::peek(&b, account.store.as_ref(), &rk.words()).await.expect("the look").lock);
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::Opened);
    assert!(restored.vault_joined);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    b.lock().lock();
    assert!(b.lock().unlock(FORGOTTEN).await.unwrap(), "the old secret stays");
    assert!(veydan_core::settings::get(&b.core.db, restore::RESTORE_PENDING).await.is_none(), "the restore is done");
    // Done: a restore once more is refused, as on any device with an identity.
    let e = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, code::IDENTITY_EXISTS);
    b.core.db.close().await;
}

/// QA 2026-12-10, N2: the network goes while the key row is taken from the
/// vault («Забираем замок из хранилища…»), the secret remembered right.
/// The restore says Veydan Cloud was not reached — never a storage that
/// refused, which the screen read as «enter the PIN before and try
/// again» — and the same words and secret, online again, restore it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_network_gone_while_the_key_row_is_taken_is_said_as_such_and_the_same_try_goes_again() {
    let (account, rk) = account_under_the_words_of_a().await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let cut = b.cut.clone();
    let on_the_way = move |phase: Phase| {
        if phase == Phase::KeyRow {
            cut.store(true, Ordering::SeqCst);
        }
    };
    let e = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &on_the_way)
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, code::NO_HOST, "{e:?}");
    assert!(b.identity.get().is_none(), "nothing of the identity");

    b.cut.store(false, Ordering::SeqCst);
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the same try, online");
    assert_eq!(restored.lock, LockOutcome::Opened);
    assert!(restored.vault_joined);
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    b.lock().lock();
    assert!(b.lock().unlock(FORGOTTEN).await.unwrap(), "the secret remembered stays");
    b.core.db.close().await;
}

/// Path G of the fork of words (2026-12-07): the account has its words —
/// the escrow is under them — and the lock is under 12 words of its own.
/// The person restores with the words of the account and the secret of
/// the lock they remember. The row opened with the secret and kept the
/// wrap of the other words: the words just typed did not open the lock of
/// the account they restored. The wrap is put under the words typed, the
/// row says that the account holds its recovery, the secret stays, and
/// what the key of the lock encrypted still reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_words_of_the_account_and_the_secret_remembered_put_the_lock_under_those_words() {
    let (account, rk, _escrow) = account(true).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::Opened);
    b.lock().recovery_check(&rk.words()).await.expect("the words typed open the lock");
    assert_eq!(
        b.lock().recovery_check(&account.words_of_a).await.unwrap_err(),
        veydan_lock::Error::RecoveryInvalid,
        "the words of the lock are retired"
    );
    assert!(b.lock().recovery_held().await.unwrap());
    let row = b.key_row().await.unwrap();
    assert_eq!(row["vault_id"], account.row_vault_id, "the same key");
    assert_eq!((&row["recovery_version"], &row["recovery_holder"]), (&serde_json::json!(2), &serde_json::json!(1)));
    let (key, _) = b.lock().require_open().unwrap();
    assert_eq!(veydan_lock::decrypt_field(&key, "row-1", "password", &account.field_of_a).unwrap(), "hunter2");
    b.lock().lock();
    assert!(b.lock().unlock(FORGOTTEN).await.unwrap(), "the old secret stays");
    b.core.db.close().await;
}

/// Review of pq/fork, round 2 (5): the words typed are checked to be the
/// account's in force before the lock is put under them. Words a reissue
/// retired restore the account while their escrow stands beside the one
/// that replaced it; the lock is under the words in force, and the wrap
/// under the retired ones took it from them — on every device the row
/// reaches. Two escrows of the account: the wrap is left alone. So is it
/// by a storage that does not tell what the account holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retired_words_and_the_secret_remembered_leave_the_lock_under_the_words_in_force() {
    // The lock is under the words of A, and the account holds their
    // escrow beside the one of `retired`.
    let (two, retired, escrow) = account(true).await;
    let in_force = RecoveryKey::from_words(&two.words_of_a).unwrap();
    reseal(&two, &in_force, &escrow).await;
    let b = Device::new(two.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let restored = restore::restore(&b, two.store.as_ref(), &boxed, &retired.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::Opened);
    b.lock().recovery_check(&two.words_of_a).await.expect("the words in force open the lock as before");
    assert_eq!(b.lock().recovery_check(&retired.words()).await.unwrap_err(), veydan_lock::Error::RecoveryInvalid);
    assert!(b.lock().recovery_held().await.unwrap(), "the account has its words all the same");
    b.core.db.close().await;

    // One escrow, and a host that does not say so: a doubt, nothing put.
    let (account, rk, _escrow) = account(true).await;
    *account.objects.untold.lock().unwrap() = true;
    let c = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    restore::restore(&c, account.store.as_ref(), &boxed, &rk.words(), given(FORGOTTEN, true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    c.lock().recovery_check(&account.words_of_a).await.expect("the wrap in place is left");
    assert_eq!(c.lock().recovery_check(&rk.words()).await.unwrap_err(), veydan_lock::Error::RecoveryInvalid);
    c.core.db.close().await;
}

/// The row the vault brings has no lock and a second wrap left from when
/// one was set (turning the lock off keeps it). The words of the account
/// restore it, and a lock set later opened with the words of before.
/// The wrap goes when the words typed are the account's in force, the
/// lock set later issues none of its own, and the old ones open nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_without_a_lock_drops_a_second_wrap_left_from_when_one_was_set() {
    let (account, rk, _escrow) = account(false).await;
    // Device A set a lock, turned it off, and its row went to the vault.
    let a = Device::new(account.vault_dir.path()).await;
    let before = a.lock().set(Some(FORGOTTEN.into()), None, None, None).await.unwrap().expect("the words of the lock");
    a.lock().set(None, Some(FORGOTTEN.into()), None, None).await.unwrap();
    let row = a.key_row().await.unwrap();
    assert!(!row["recovery_wrapped_key"].is_null(), "turning the lock off keeps the second wrap");
    a.engine(&account.vmk, &account.vault_id, "device-a")
        .push(
            &mut LocalState::default(),
            vec![Op {
                entity_type: "password_vault".into(),
                entity_id: veydan_lock::ROW_ID.into(),
                hlc: Hlc { wall_ms: 1_791_012_345_000, counter: 0, device_id: "device-a".into() },
                deleted: false,
                payload: row,
            }],
        )
        .await
        .unwrap();
    a.core.db.close().await;

    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::NoLock);
    let row = b.key_row().await.unwrap();
    assert!(row["recovery_wrapped_key"].is_null(), "the wrap of before went");
    assert_eq!(row["recovery_holder"], serde_json::json!(1));
    let own = b.lock().set(Some(NEW_PIN.into()), None, Some("pin".into()), None).await.unwrap();
    assert_eq!(own, None, "no words of the lock beside those of the account");
    assert!(b.lock().recovery_check(&before).await.is_err(), "the words of before open nothing");
    b.core.db.close().await;
}

/// The same for an account without a lock: the words restored it, and a
/// lock set on this device later issues no words of its own beside them
/// (path C after a restore) — the row was told that the account holds
/// its recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_set_after_a_restore_without_one_issues_no_words_of_its_own() {
    let (account, rk, _escrow) = account(false).await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::NoLock);
    assert!(b.lock().recovery_held().await.unwrap(), "the account holds the recovery of a lock to come");
    let own = b.lock().set(Some(NEW_PIN.into()), None, Some("pin".into()), None).await.unwrap();
    assert_eq!(own, None, "no words of the lock beside those of the account");
    b.core.db.close().await;
}

/// After a wrong old secret the person sets a new one instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_wrong_old_secret_a_new_one_is_set() {
    let (account, rk) = account_under_the_words_of_a().await;
    let b = Device::new(account.vault_dir.path()).await;
    let boxed = MemoryBox::default();
    restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given("not it", true), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .err()
        .unwrap();
    let restored = restore::restore(&b, account.store.as_ref(), &boxed, &rk.words(), given(NEW_PIN, false), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore");
    assert_eq!(restored.lock, LockOutcome::Kept);
    b.lock().lock();
    assert!(b.lock().unlock(NEW_PIN).await.unwrap());
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    b.core.db.close().await;
}

// ── The post-quantum secret of the account (internal/pq-plan.md, 2д-2) ──────

const PQS: [u8; 32] = [0x51; 32];
const PQS_NEXT: [u8; 32] = [0x52; 32];

/// Seals `escrow` under `rk` into vstore as version 2 with the secret.
async fn reseal_with_secret(account: &Account, rk: &RecoveryKey, base: &Escrow, pq: (u32, [u8; 32])) {
    let plain = escrow::Plain {
        base: base.clone(),
        pq: Some(veydan_recovery::PqSecret::new(pq.0, pq.1).unwrap()),
        withheld: None,
        sealed_off: false,
        by_account: false,
    };
    let sealed = escrow::seal_plain(rk, &plain).await.unwrap();
    account
        .store
        .put(&rk.escrow_auth().unwrap().escrow_address(), &sealed)
        .await
        .unwrap();
}

async fn restore_on(b: &Device, account: &Account, rk: &RecoveryKey, boxed: &MemoryBox) -> restore::Restored {
    restore::restore(b, account.store.as_ref(), boxed, &rk.words(), secret(), Vault::Join, &escrow::ClassicalAnswers::default(), &|_| {})
        .await
        .expect("the restore")
}

/// An escrow of version 2 brings the secret of the account with the key:
/// the messenger takes it after the identity is in, the device is a holder
/// at once, and the box remembers that the writer of that escrow knew of
/// no share of the words.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_twelve_words_bring_the_secret_an_escrow_of_version_2_carries() {
    let (account, rk, base) = account(false).await;
    reseal_with_secret(&account, &rk, &base, (1, PQS)).await;
    let address = rk.escrow_auth().unwrap().escrow_address();
    let pq = TestPq::of_account(Some((1, PQS)));
    let b = Device::with_pq(account.vault_dir.path(), &pq).await;
    let boxed = MemoryBox::default();

    let restored = restore_on(&b, &account, &rk, &boxed).await;

    assert_eq!(
        (restored.pq_installed, restored.pq_refused.clone(), restored.unconfirmed),
        (true, None, None)
    );
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    assert_eq!(*pq.secret.lock().unwrap(), Some((1, PQS)));
    assert_eq!(*pq.noted.lock().unwrap(), vec![(1, None)]);
    // From the key to the secret the messenger turns nothing on by
    // itself: a session that starts with the key would make a second
    // secret beside the one on its way.
    assert_eq!(*pq.did.lock().unwrap(), vec!["held", "key", "secret", "let go"]);
    let state = escrow::load_state(&boxed).await.unwrap().unwrap();
    assert_eq!((state.pq_generation, state.pq_withheld), (1, None));
    assert_eq!(escrow::shares_of(&boxed, &address).await.unwrap(), escrow::Shares::Never);
    // A look at the escrow before the restore reads either version.
    let c = Device::new(account.vault_dir.path()).await;
    assert!(!restore::peek(&c, account.store.as_ref(), &rk.words()).await.expect("peek").lock);
    // A product whose messenger keeps no secret restores the account alone.
    let alone = restore_on(&c, &account, &rk, &MemoryBox::default()).await;
    assert_eq!((alone.pq_installed, alone.pq_refused, alone.unconfirmed), (false, None, None));
    assert_eq!(c.identity.load_keys().await.unwrap(), NSEC);
    b.core.db.close().await;
    c.core.db.close().await;
}

/// The storage of the account holds another vault than the escrow names:
/// the secret the escrow carries comes all the same, and the device is a
/// holder when it joins what the storage holds (§7).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_secret_comes_when_the_storage_holds_another_vault() {
    let (account, rk, base) = account(false).await;
    reseal_with_secret(&account, &rk, &base, (1, PQS)).await;
    let other = tempfile::tempdir().unwrap();
    Engine::create(Box::new(LocalDir::new(other.path())), "the passphrase of the vault there", "device-c").await.unwrap();
    let pq = TestPq::of_account(Some((1, PQS)));
    let b = Device::with_pq(other.path(), &pq).await;

    let restored = restore_on(&b, &account, &rk, &MemoryBox::default()).await;

    assert!(restored.vault_absent && !restored.vault_joined);
    assert_eq!((restored.pq_installed, restored.pq_refused.clone(), restored.unconfirmed), (true, None, None));
    assert_eq!(restored.lock, LockOutcome::NoLock);
    assert_eq!(*pq.secret.lock().unwrap(), Some((1, PQS)));
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC);
    b.core.db.close().await;
}

/// A restore that does not bring the secret the account has says so, and
/// is not told as a success of the protection: an escrow of before a
/// reset (its secret is refused), and an escrow without the secret — of
/// version 1, as an account whose trusted people hold shares of the words
/// has it — on an account with a record. The account itself is restored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_that_leaves_the_device_to_be_confirmed_says_so() {
    let (account, rk, base) = account(false).await;
    let address = rk.escrow_auth().unwrap().escrow_address();

    // The secret was made anew after the escrow was written.
    reseal_with_secret(&account, &rk, &base, (1, PQS)).await;
    let pq = TestPq::of_account(Some((2, PQS_NEXT)));
    let b = Device::with_pq(account.vault_dir.path(), &pq).await;
    let restored = restore_on(&b, &account, &rk, &MemoryBox::default()).await;
    assert!(!restored.pq_installed);
    assert_eq!(restored.pq_refused.as_deref(), Some(pq_code::STALE));
    assert_eq!(restored.unconfirmed, Some(2), "with the generation of the record");
    assert_eq!(b.identity.load_keys().await.unwrap(), NSEC, "the account is restored");
    assert_eq!(*pq.secret.lock().unwrap(), None);
    assert_eq!(*pq.noted.lock().unwrap(), vec![(1, None)], "the words carry the secret of before");

    // Another secret under the generation of the record.
    let pq = TestPq::of_account(Some((1, PQS_NEXT)));
    let c = Device::with_pq(account.vault_dir.path(), &pq).await;
    let restored = restore_on(&c, &account, &rk, &MemoryBox::default()).await;
    assert_eq!(restored.pq_refused.as_deref(), Some(pq_code::CONFLICT));
    assert_eq!(restored.unconfirmed, Some(1));

    // Trusted people hold shares of the words: the escrow is version 1
    // and says 2 of 3. The record of the account is asked for, the device
    // ends to be confirmed, and the words are marked as shared.
    let mut shared = base.clone();
    shared.recovery = RecoveryParams { k: 2, n: 3, generation: 1 };
    reseal(&account, &rk, &shared).await;
    let pq = TestPq::of_account(Some((1, PQS)));
    let d = Device::with_pq(account.vault_dir.path(), &pq).await;
    let boxed = MemoryBox::default();
    let restored = restore_on(&d, &account, &rk, &boxed).await;
    assert_eq!(
        (restored.pq_installed, restored.pq_refused.clone(), restored.unconfirmed),
        (false, None, Some(1))
    );
    assert_eq!(*pq.looked.lock().unwrap(), 1, "the relays were asked before the answer");
    assert_eq!(*pq.noted.lock().unwrap(), vec![(0, None)]);
    assert_eq!(escrow::shares_of(&boxed, &address).await.unwrap(), escrow::Shares::Issued);

    // The form that keeps the secret out on purpose, version 2 with
    // `pq: null`, with no trusted people named (they were turned off):
    // the words are marked as shared all the same, and the device ends to
    // be confirmed.
    let sealed_off = escrow::seal_plain(&rk, &escrow::Plain::sealed_off(base.clone(), None)).await.unwrap();
    account.store.put(&address, &sealed_off).await.unwrap();
    let pq = TestPq::of_account(Some((1, PQS)));
    let f = Device::with_pq(account.vault_dir.path(), &pq).await;
    let boxed = MemoryBox::default();
    let restored = restore_on(&f, &account, &rk, &boxed).await;
    assert_eq!(
        (restored.pq_installed, restored.pq_refused.clone(), restored.unconfirmed),
        (false, None, Some(1))
    );
    assert_eq!(f.identity.load_keys().await.unwrap(), NSEC);
    assert_eq!(*pq.noted.lock().unwrap(), vec![(0, None)]);
    assert_eq!(escrow::shares_of(&boxed, &address).await.unwrap(), escrow::Shares::Issued);
    f.core.db.close().await;

    // An escrow of version 1 of an account without a secret: nothing is
    // missing, and of the shares nothing is known.
    reseal(&account, &rk, &base).await;
    let pq = TestPq::of_account(None);
    let e = Device::with_pq(account.vault_dir.path(), &pq).await;
    let boxed = MemoryBox::default();
    let restored = restore_on(&e, &account, &rk, &boxed).await;
    assert_eq!(
        (restored.pq_installed, restored.pq_refused.clone(), restored.unconfirmed, restored.unconfirmed_unknown),
        (false, None, None, false)
    );
    assert_eq!(escrow::shares_of(&boxed, &address).await.unwrap(), escrow::Shares::Unknown);
    // The relays silent: neither «to be confirmed» nor «no protection» is
    // told (seventh review, S17).
    let pq = TestPq::of_account(None);
    *pq.silent.lock().unwrap() = true;
    let g = Device::with_pq(account.vault_dir.path(), &pq).await;
    let restored = restore_on(&g, &account, &rk, &MemoryBox::default()).await;
    assert_eq!((restored.unconfirmed, restored.unconfirmed_unknown), (None, true));
    g.core.db.close().await;
    for device in [&b, &c, &d, &e] {
        device.core.db.close().await;
    }
}
