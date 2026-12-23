// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Download: fetch the chunks, several at once, each from the first server
//! that has it, and check the hash of every ciphertext; then decrypt and
//! join them in order (assembling), check the hash of the whole file
//! (verifying) and move it into the cache.
//!
//! The cache is keyed by the plaintext SHA-256 (`<cache>/<sha256>/<name>`),
//! so the same file received twice is stored once and names never collide.
//! Verified chunks are kept as `<cache>/tmp/<sha256>-<ciphertext id>/<index>`
//! until the file is complete: an interrupted download continues where it
//! stopped, whichever chunks it had. They are verified once per run before
//! anything is fetched (checking); an automatic retry within the run
//! fetches only what is still missing and reads nothing twice.
//!
//! The same picture sent twice is encrypted twice with different keys: the
//! two downloads have the same plaintext hash and must not share chunks,
//! so the folder is named by the ciphertext too, and one download at a
//! time works in a folder.

use crate::backend::BackendError;
use crate::control::{pauses, TransferCtx, CANCEL};
use crate::crypto::{sha256_hex, TAG_LEN};
use crate::descriptor::{safe_name, ChunkRef, MediaDescriptor};
use crate::progress::TransferStage;
use async_trait::async_trait;
use futures_util::StreamExt as _;
use messenger_core::{MessengerError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

/// Reads a blob by url. The real one is HTTP; tests read from memory.
#[async_trait]
pub trait BlobFetcher: Send + Sync {
    /// `Ok(None)` = this server does not have it (try the next one).
    async fn fetch(&self, url: &str, max_bytes: u64) -> Result<Option<Vec<u8>>>;

    /// `fetch`, adding the bytes received so far to `got`, which starts
    /// from 0 with every call. One that cannot tell adds them at the end.
    async fn fetch_counted(&self, url: &str, max_bytes: u64, got: &AtomicU64) -> Result<Option<Vec<u8>>> {
        got.store(0, Ordering::Relaxed);
        let out = self.fetch(url, max_bytes).await?;
        if let Some(b) = &out {
            got.fetch_add(b.len() as u64, Ordering::Relaxed);
        }
        Ok(out)
    }

    /// Lets the connections kept for the requests before go: the next
    /// account on the device opens its own.
    fn forget_connections(&self) {}
}

/// The servers of an attachment are the sender's word: they are asked
/// only over https and on the open internet, redirects included
/// (`messenger_http::public_builder`).
///
/// Its connections serve the chunks that follow ([`messenger_http::Kept`]):
/// a TCP and TLS connection of its own for each chunk cost two round trips
/// and started the speed from nothing again every chunk, which a phone's
/// long round trips paid most. The fetcher keeps its own: the media service
/// of one account, one set of connections: the runtime lets them go when
/// another account begins (`MediaService::forget_connections`).
pub struct HttpFetcher {
    kept: messenger_http::Kept,
    /// Off only for the tests of a server on this machine.
    public_only: bool,
}

/// Redirects one chunk may follow.
const MAX_REDIRECTS: usize = 10;
/// The time to connect, and to read a whole chunk.
const CONNECT: Duration = Duration::from_secs(10);
const TOTAL: Duration = Duration::from_secs(600);

impl HttpFetcher {
    pub fn new() -> Result<Self> {
        Ok(Self { kept: messenger_http::Kept::public(MAX_REDIRECTS), public_only: true })
    }

    /// A fetcher that reaches a server on this machine over plain http
    /// (tests and tools): the rules of the project's servers.
    pub fn inside() -> Self {
        Self { kept: messenger_http::Kept::own(), public_only: false }
    }
}

/// A failed request as a stable code with the details after it.
fn network(e: reqwest::Error) -> MessengerError {
    let code = if e.is_timeout() { "err.timeout" } else { "err.network" };
    MessengerError::Transport(format!("{code}: {e}"))
}

#[async_trait]
impl BlobFetcher for HttpFetcher {
    async fn fetch(&self, url: &str, max_bytes: u64) -> Result<Option<Vec<u8>>> {
        self.fetch_counted(url, max_bytes, &AtomicU64::new(0)).await
    }

    async fn fetch_counted(&self, url: &str, max_bytes: u64, got: &AtomicU64) -> Result<Option<Vec<u8>>> {
        // The whole read is one attempt: a chunk half read the old way is read
        // again the new way.
        messenger_http::following_route(&crate::backend::host_of(url), || self.fetch_once(url, max_bytes, got))
            .await
            .map_err(|e| MessengerError::Transport(format!("err.network: {e}")))?
    }

    fn forget_connections(&self) {
        self.kept.forget();
    }
}

impl HttpFetcher {
    async fn fetch_once(&self, url: &str, max_bytes: u64, got: &AtomicU64) -> Result<Option<Vec<u8>>> {
        got.store(0, Ordering::Relaxed);
        // A literal address never goes to the resolver that checks names.
        if self.public_only {
            messenger_http::Target::parse(url)?;
        }
        // Asked at every attempt: one made again because the way to the
        // host changed takes a client of the new way.
        let http = self.kept.client(&crate::backend::host_of(url), CONNECT, TOTAL, "")?;
        let mut resp = http.get(url).send().await.map_err(network)?;
        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            let code = BackendError { status: Some(status), message: String::new() }.code();
            return Err(MessengerError::Transport(format!("{code}: http {status}")));
        }
        if resp.content_length().is_some_and(|n| n > max_bytes) {
            return Err(MessengerError::Invalid("err.blob_too_large".into()));
        }
        // Never trust the length header alone: stop reading past the limit.
        // Room for what it says is made at once, so the chunk is not copied
        // as it grows.
        let mut out = Vec::with_capacity(resp.content_length().unwrap_or(0).min(max_bytes) as usize);
        while let Some(part) = resp.chunk().await.map_err(network)? {
            if (out.len() + part.len()) as u64 > max_bytes {
                return Err(MessengerError::Invalid("err.blob_too_large".into()));
            }
            out.extend_from_slice(&part);
            got.fetch_add(part.len() as u64, Ordering::Relaxed);
        }
        Ok(Some(out))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DownloadOutcome {
    Done(PathBuf),
    Paused,
    Cancelled,
}

/// What the transfer row keeps of a download: how far it got.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadState {
    pub chunks_done: u32,
    pub chunks_total: u32,
    pub chunk_size: u64,
    /// The folder under `<cache>/tmp` its chunks wait in, so a cancel
    /// can remove them without the message at hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The user started the last run (not the automatic path): one the
    /// app's closing interrupted starts again by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
}

pub fn cached_path(cache_dir: &Path, d: &MediaDescriptor) -> PathBuf {
    cache_dir.join(&d.sha256).join(safe_name(&d.name))
}

/// Where the chunks of this one encrypted copy wait. Named by the plaintext
/// (to find it by eye) and by the chunk table, which only this copy has.
pub(crate) fn tmp_dir(cache_dir: &Path, d: &MediaDescriptor) -> PathBuf {
    cache_dir.join("tmp").join(tmp_name(d))
}

/// The name of that folder.
pub(crate) fn tmp_name(d: &MediaDescriptor) -> String {
    let mut h = Sha256::new();
    for c in &d.chunks {
        h.update(c.sha256.as_bytes());
    }
    let copy = hex::encode(h.finalize());
    format!("{}-{}", d.sha256, &copy[..16])
}

/// One download at a time per folder, in this process.
fn folder_lock(dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut map = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, w| w.strong_count() > 0);
    if let Some(lock) = map.get(dir).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(dir.to_path_buf(), Arc::downgrade(&lock));
    lock
}

/// Folders of the old naming (`tmp/<sha256>`) were shared by every copy of
/// a file and may hold a mix of them: nothing in them can be trusted to
/// resume from. Downloads start again in folders of their own.
pub async fn drop_shared_folders(cache_dir: &Path) {
    let Ok(mut dir) = tokio::fs::read_dir(cache_dir.join("tmp")).await else { return };
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

/// Folders a download left empty under `<cache>/tmp` (it failed before a
/// chunk was stored, by a build that kept them): each one goes. Only
/// names of ours, only empty ones; one a download works in now is left.
pub async fn drop_empty_folders(cache_dir: &Path) {
    let Ok(mut dir) = tokio::fs::read_dir(cache_dir.join("tmp")).await else { return };
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| ours(n)) else { continue };
        let tmp = cache_dir.join("tmp").join(name);
        let lock = folder_lock(&tmp);
        if let Ok(_guard) = lock.try_lock() {
            // Removes a folder only while it is empty.
            let _ = tokio::fs::remove_dir(&tmp).await;
        };
    }
}

/// The file when it is already in the cache and intact in size.
///
/// The cache is keyed by the plaintext hash, so the same bytes received
/// under another name (a photo sent again, a file renamed) lie in the same
/// folder under the first name. Such a file is found too, and its own name
/// is made beside it (a hard link, a copy where links are refused), so
/// whatever reads the name of the path (the extension a "save as" gives,
/// what opens it) reads this name.
pub async fn cached(cache_dir: &Path, d: &MediaDescriptor) -> Option<PathBuf> {
    let p = cached_path(cache_dir, d);
    match tokio::fs::metadata(&p).await {
        Ok(m) if m.is_file() && m.len() == d.size => return Some(p),
        // Not a file of this size: never written over.
        Ok(_) => return None,
        Err(_) => {}
    }
    let size = d.size;
    blocking(move || under_another_name(&p, size)).await.ok().flatten()
}

/// Where a copy is written before it takes its name: in the folder of the
/// file, a name no file of the cache has (`safe_name` drops leading dots).
const COPYING: &str = ".copying-";

/// `want` made from another file of `size` bytes in its folder, if there
/// is one; see `cached`. A file that appears at `want` meanwhile (a
/// download of the same bytes ends) is never written over: it is taken
/// when its size is right.
fn under_another_name(want: &Path, size: u64) -> Option<PathBuf> {
    let dir = want.parent()?;
    let source = std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let name = e.file_name();
        let name = name.to_str()?;
        // `file_type` does not follow a link: a regular file only.
        let file = e.file_type().ok()?.is_file() && !name.starts_with('.');
        (file && e.metadata().ok()?.len() == size).then(|| e.path())
    })?;
    let taken = || std::fs::metadata(want).ok().filter(|m| m.is_file() && m.len() == size).map(|_| want.to_path_buf());
    match std::fs::hard_link(&source, want) {
        Ok(()) => return Some(want.to_path_buf()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return taken(),
        Err(_) => {}
    }
    // No links here (a phone may refuse them): a copy, under a name of its
    // own until it is whole.
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let copy = dir.join(format!("{COPYING}{stamp:x}-{}", std::process::id()));
    let made = std::fs::copy(&source, &copy).is_ok_and(|n| n == size);
    // The rename would replace a file that appeared since the look: only
    // the same bytes ever take this name, yet it is not done.
    let placed = made && std::fs::symlink_metadata(want).is_err() && std::fs::rename(&copy, want).is_ok();
    if !placed {
        let _ = std::fs::remove_file(&copy);
    }
    taken()
}

/// Blocking work off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| MessengerError::Other(e.to_string()))
}

/// Is chunk `c` on disk at `part`, whole and untouched?
async fn have(part: &Path, c: &ChunkRef) -> bool {
    let (part, c) = (part.to_path_buf(), c.clone());
    blocking(move || match std::fs::read(&part) {
        Ok(bytes) => bytes.len() as u64 == c.size && sha256_hex(&bytes) == c.sha256,
        Err(_) => false,
    })
    .await
    .unwrap_or(false)
}

/// The servers of one download, and those of them that did not answer a
/// chunk (two tries, no answer): the chunks after it ask the others first
/// and that one last, instead of each waiting out its timeout again (ten
/// seconds a try to connect). One that answers again is asked first again.
struct Servers<'a> {
    list: &'a [String],
    silent: Vec<AtomicBool>,
}

impl<'a> Servers<'a> {
    fn new(list: &'a [String]) -> Self {
        Self { list, silent: list.iter().map(|_| AtomicBool::new(false)).collect() }
    }

    /// The order for the next chunk: those that answer, as the sender
    /// listed them, then those that did not.
    fn order(&self) -> Vec<usize> {
        let silent = |i: &usize| self.silent[*i].load(Ordering::Relaxed);
        let all = 0..self.list.len();
        all.clone().filter(|i| !silent(i)).chain(all.filter(silent)).collect()
    }
}

/// The chunk from the first server that has it. When every server of the
/// list said it has no such chunk (a 404 on its last try), the file is
/// gone for good (`err.gone`): a server keeps a file for a while after its
/// last download, and old history outlives it. A server that failed
/// otherwise (unreachable, an error, a chunk that did not match) might
/// still have it: then the failure is the last server's, as before
/// (`err.not_found` when that one said it has none).
async fn fetch_chunk(fetcher: &dyn BlobFetcher, servers: &Servers<'_>, c: &ChunkRef, got: &AtomicU64) -> Result<Vec<u8>> {
    let mut last = MessengerError::Transport("err.not_found".into());
    // Every server asked so far said it has no such chunk.
    let mut none_has_it = !servers.list.is_empty();
    for k in servers.order() {
        let url = MediaDescriptor::chunk_url(&servers.list[k], &c.sha256);
        let mut answered = false;
        // How the last try of this server ended: it has no such chunk.
        let mut absent = false;
        // Two tries per server: a hiccup should not send us to a mirror.
        for _ in 0..2 {
            let fetched = fetcher.fetch_counted(&url, c.size, got).await;
            if fetched.is_ok() {
                answered = true;
                servers.silent[k].store(false, Ordering::Relaxed);
            }
            absent = matches!(fetched, Ok(None));
            match fetched {
                Ok(Some(bytes)) => {
                    let want = c.clone();
                    let (ok, bytes) = blocking(move || (bytes.len() as u64 == want.size && sha256_hex(&bytes) == want.sha256, bytes)).await?;
                    if ok {
                        return Ok(bytes);
                    }
                    last = MessengerError::Crypto("err.chunk_hash_mismatch".into());
                    break;
                }
                Ok(None) => {
                    last = MessengerError::Transport("err.not_found".into());
                    break;
                }
                Err(e) => last = e,
            }
        }
        none_has_it &= absent;
        if !answered {
            servers.silent[k].store(true, Ordering::Relaxed);
        }
    }
    got.store(0, Ordering::Relaxed);
    if none_has_it {
        return Err(MessengerError::Transport(messenger_store::media::REASON_GONE.into()));
    }
    Err(last)
}

/// Remove the folder of a cancelled download. A write dropped with the
/// download may still be finishing; one more try after it.
async fn remove_tmp(tmp: &Path) {
    if tokio::fs::remove_dir_all(tmp).await.is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = tokio::fs::remove_dir_all(tmp).await;
    }
}

/// A name of a folder of ours under `<cache>/tmp` (`tmp_name`).
fn ours(name: &str) -> bool {
    name.len() == 64 + 1 + 16 && name.bytes().enumerate().all(|(i, b)| if i == 64 { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Remove what a download of `d` keeps on disk to resume from, unless
/// another download works in that folder now.
pub async fn discard(cache_dir: &Path, d: &MediaDescriptor) {
    discard_folder(cache_dir, &tmp_name(d)).await;
}

/// `discard` by the name of the folder (`DownloadState::folder`). A name
/// that is not one of ours is left alone.
pub async fn discard_folder(cache_dir: &Path, name: &str) {
    if !ours(name) {
        return;
    }
    let tmp = cache_dir.join("tmp").join(name);
    let lock = folder_lock(&tmp);
    if let Ok(_guard) = lock.try_lock() {
        remove_tmp(&tmp).await;
    };
}

/// Download into the cache. `extra_servers` are tried after the ones the
/// sender listed (our own mirrors). `on_chunk(done_bytes, chunks_done)`
/// after the chunks on disk are checked and after every chunk fetched. A
/// pause of `ctx.control` drops the requests in flight at once and keeps
/// the chunks on disk; a cancel removes them.
pub async fn download(
    fetcher: &dyn BlobFetcher,
    d: &MediaDescriptor,
    extra_servers: &[String],
    cache_dir: &Path,
    ctx: &TransferCtx,
    on_chunk: &(dyn Fn(u64, u32) + Send + Sync),
) -> Result<DownloadOutcome> {
    d.validate()?;
    let n = d.chunks.len() as u32;
    ctx.live.start(n, d.chunk_size);
    let all_found = || {
        for (i, c) in d.chunks.iter().enumerate() {
            ctx.live.found(i, plain_of(c));
        }
    };
    if let Some(p) = cached(cache_dir, d).await {
        all_found();
        return Ok(DownloadOutcome::Done(p));
    }
    let mut servers = d.servers.clone();
    for s in extra_servers {
        if !servers.contains(s) {
            servers.push(s.clone());
        }
    }
    let tmp = tmp_dir(cache_dir, d);
    let lock = folder_lock(&tmp);
    let stopped = |stop: u8| if pauses(stop) { DownloadOutcome::Paused } else { DownloadOutcome::Cancelled };
    let _guard = tokio::select! {
        biased;
        stop = ctx.control.stopped() => return Ok(stopped(stop)),
        guard = lock.lock() => guard,
    };
    // Whoever held the folder before may have finished the file.
    if let Some(p) = cached(cache_dir, d).await {
        all_found();
        return Ok(DownloadOutcome::Done(p));
    }

    let work = fetch_and_join(fetcher, d, &servers, cache_dir, &tmp, ctx, on_chunk);
    tokio::select! {
        biased;
        stop = ctx.control.stopped() => {
            if stop == CANCEL {
                remove_tmp(&tmp).await;
            }
            Ok(stopped(stop))
        }
        done = work => {
            // A failure before any chunk was stored leaves nothing to go on
            // from: no empty folder stays behind (one per file of an old
            // history the servers no longer hold). Still under the lock of
            // the folder; one with chunks in it is not removed.
            if done.is_err() {
                let _ = tokio::fs::remove_dir(&tmp).await;
            }
            done
        }
    }
}

/// The plaintext size of a chunk: what it counts for in the progress.
fn plain_of(c: &ChunkRef) -> u64 {
    c.size.saturating_sub(TAG_LEN as u64)
}

/// Chunk files in `tmp` by index (finished ones only, not `.part`).
async fn on_disk(tmp: &Path) -> Vec<usize> {
    let tmp = tmp.to_path_buf();
    blocking(move || {
        let Ok(dir) = std::fs::read_dir(&tmp) else { return Vec::new() };
        dir.flatten().filter_map(|e| e.file_name().to_str().and_then(|n| n.parse::<usize>().ok())).collect()
    })
    .await
    .unwrap_or_default()
}

/// Chunks on disk this run has not verified yet: the ones `download`
/// checks first, before it fetches.
async fn to_check(tmp: &Path, d: &MediaDescriptor, live: &crate::progress::Live) -> Vec<usize> {
    on_disk(tmp).await.into_iter().filter(|i| *i < d.chunks.len() && !live.is_done(*i)).collect()
}

/// Does `download` check chunks on disk first (the checking stage), given
/// what this run counted done already?
pub async fn will_check(cache_dir: &Path, d: &MediaDescriptor, live: &crate::progress::Live) -> bool {
    !to_check(&tmp_dir(cache_dir, d), d, live).await.is_empty()
}

pub(crate) async fn fetch_and_join(
    fetcher: &dyn BlobFetcher,
    d: &MediaDescriptor,
    servers: &[String],
    cache_dir: &Path,
    tmp: &Path,
    ctx: &TransferCtx,
    on_chunk: &(dyn Fn(u64, u32) + Send + Sync),
) -> Result<DownloadOutcome> {
    let key = d.file_key()?;
    tokio::fs::create_dir_all(tmp).await?;

    // Checking: chunks an earlier run left on disk are verified, several
    // at once, before anything is fetched. Those this run verified or
    // fetched already are not read again.
    let kept = to_check(tmp, d, &ctx.live).await;
    if !kept.is_empty() {
        ctx.live.set_stage(TransferStage::Checking);
        let mut checks = futures_util::stream::iter(kept)
            .map(|i| async move { (i, have(&tmp.join(i.to_string()), &d.chunks[i]).await) })
            .buffer_unordered(ctx.workers.max(1));
        while let Some((i, ok)) = checks.next().await {
            if ok {
                ctx.live.found(i, plain_of(&d.chunks[i]));
            } else {
                // Missing from now on: a retry within the run fetches it
                // and never checks it again.
                let _ = tokio::fs::remove_file(tmp.join(i.to_string())).await;
            }
        }
    }
    // How far it got goes to the row at once, so a view after a restart
    // can say "chunk 150 of 200" even when nothing more arrives.
    on_chunk(ctx.live.confirmed(), ctx.live.marked());

    // Every missing chunk fetched and verified on disk (still encrypted),
    // several at once.
    ctx.live.set_stage(TransferStage::Downloading);
    let missing: Vec<usize> = (0..d.chunks.len()).filter(|i| !ctx.live.is_done(*i)).collect();
    let next = AtomicUsize::new(0);
    let failed = watch::channel(false).0;
    let servers = Servers::new(servers);
    let workers = (0..ctx.workers.max(1)).map(|_| fetch_worker(fetcher, d, &servers, tmp, ctx, &missing, &next, &failed, on_chunk));
    // The first chunk that fails for good stops the others; a chunk on its
    // way to the disk is written whole first.
    for result in futures_util::future::join_all(workers).await {
        result?;
    }

    // Decrypt in order into one file, hashing the plaintext.
    ctx.live.set_assembled(0);
    ctx.live.set_stage(TransferStage::Assembling);
    let assembled = tmp.join("assembled");
    let mut out = tokio::fs::File::create(&assembled).await?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    for i in 0..d.chunks.len() {
        let (part, key, mut h) = (tmp.join(i.to_string()), key.clone(), std::mem::take(&mut hasher));
        let (h, plain) = blocking(move || -> Result<_> {
            let cipher = std::fs::read(&part)?;
            let plain = key
                .decrypt_chunk(i as u32, &cipher)
                .map_err(|_| MessengerError::Crypto("err.chunk_auth_failed".into()))?;
            h.update(&plain);
            Ok((h, plain))
        })
        .await??;
        hasher = h;
        written += plain.len() as u64;
        out.write_all(&plain).await?;
        ctx.live.set_assembled(i as u32 + 1);
    }
    out.flush().await?;
    drop(out);

    ctx.live.set_stage(TransferStage::Verifying);
    if written != d.size || hex::encode(hasher.finalize()) != d.sha256 {
        let _ = tokio::fs::remove_dir_all(tmp).await;
        return Err(MessengerError::Crypto("err.file_hash_mismatch".into()));
    }
    let target = cached_path(cache_dir, d);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::rename(&assembled, &target).await?;
    let _ = tokio::fs::remove_dir_all(tmp).await;
    Ok(DownloadOutcome::Done(target))
}

/// Take the next missing chunk not taken yet until there are none, or
/// until another worker failed (`failed`), and fetch it. Whatever fails
/// here (the fetch, or the disk) stops the other workers too.
#[allow(clippy::too_many_arguments)]
async fn fetch_worker(
    fetcher: &dyn BlobFetcher,
    d: &MediaDescriptor,
    servers: &Servers<'_>,
    tmp: &Path,
    ctx: &TransferCtx,
    missing: &[usize],
    next: &AtomicUsize,
    failed: &watch::Sender<bool>,
    on_chunk: &(dyn Fn(u64, u32) + Send + Sync),
) -> Result<()> {
    let mut stop = failed.subscribe();
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        let Some(&i) = missing.get(next.fetch_add(1, Ordering::SeqCst)) else { return Ok(()) };
        let c = &d.chunks[i];
        let flight = ctx.live.begin(plain_of(c));
        let fetched = tokio::select! {
            biased;
            _ = stop.wait_for(|f| *f) => return Ok(()),
            fetched = async {
                let _slot = ctx.slot().await?;
                fetch_chunk(fetcher, servers, c, &flight.sent).await
            } => fetched,
        };
        let kept = async {
            let bytes = fetched?;
            let staging = tmp.join(format!("{i}.part"));
            // The chunk itself goes to the writing thread, not a copy of it.
            let to = staging.clone();
            blocking(move || std::fs::write(&to, bytes)).await??;
            tokio::fs::rename(&staging, tmp.join(i.to_string())).await?;
            Ok::<_, MessengerError>(())
        };
        if let Err(e) = kept.await {
            failed.send_replace(true);
            return Err(e);
        }
        flight.confirm(i);
        on_chunk(ctx.live.confirmed(), ctx.live.marked());
    }
}

/// `dest` with the extension of `src` when it has none of its own.
pub fn with_source_extension(dest: &std::path::Path, src: &std::path::Path) -> std::path::PathBuf {
    match (dest.extension(), src.extension()) {
        (None, Some(ext)) if dest.file_name().is_some() => {
            let mut name = dest.as_os_str().to_owned();
            name.push(".");
            name.push(ext);
            std::path::PathBuf::from(name)
        }
        _ => dest.to_path_buf(),
    }
}

/// Copy `src` to `dest`, which must not exist yet (`AlreadyExists` then);
/// a copy that fails half way is removed.
pub fn copy_to_new(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    let mut from = std::fs::File::open(src)?;
    let mut to = std::fs::OpenOptions::new().write(true).create_new(true).open(dest)?;
    let copied = std::io::copy(&mut from, &mut to).and_then(|_| to.sync_all());
    if copied.is_err() {
        drop(to);
        let _ = std::fs::remove_file(dest);
    }
    copied
}

/// The largest picture whose metadata is taken out as it is saved: it is
/// read whole. A larger one is saved as it is.
const MAX_SAVED_CLEAN_BYTES: u64 = 256 * 1024 * 1024;

/// What is saved of the picture at `src`: its bytes without what the file
/// tells of the shot (`strip::clean`), the pixels untouched. `None` for
/// what is saved as the file is: no picture of a format known there (told
/// by its first bytes, so a long video is never read for it), one with
/// nothing to take out, one over `MAX_SAVED_CLEAN_BYTES`.
fn saved_clean(src: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(src).ok()?;
    if file.metadata().ok()?.len() > MAX_SAVED_CLEAN_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    (&mut file).take(12).read_to_end(&mut bytes).ok()?;
    let picture = bytes.starts_with(&[0xFF, 0xD8]) || bytes.starts_with(b"\x89PNG") || bytes.starts_with(b"GIF8") || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()));
    if !picture {
        return None;
    }
    file.read_to_end(&mut bytes).ok()?;
    match crate::strip::clean(&bytes) {
        crate::strip::Cleaned::Stripped(clean) => Some(clean),
        _ => None,
    }
}

/// The file at `src` written into `out` as it is saved out of the app: a
/// picture without its metadata (`saved_clean`), anything else as it is.
/// A photo saved this way tells nothing of where and when it was taken,
/// and a gallery that sorts by the date in the file finds none: the photo
/// is as new as its saving. It reads and writes: called off the runtime's
/// threads.
pub fn write_saved(src: &std::path::Path, out: &mut impl std::io::Write) -> std::io::Result<()> {
    match saved_clean(src) {
        Some(clean) => out.write_all(&clean),
        None => std::io::copy(&mut std::fs::File::open(src)?, out).map(|_| ()),
    }
}

/// `write_saved` of `src` into `dest`, a new file when `new` (then
/// `AlreadyExists` when one is there), else written over; a saving that
/// fails half way leaves no new file.
fn save_into(src: &std::path::Path, dest: &std::path::Path, new: bool) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    if new {
        opts.create_new(true);
    } else {
        opts.create(true).truncate(true);
    }
    let mut to = opts.open(dest)?;
    let saved = write_saved(src, &mut to).and_then(|_| to.sync_all());
    if saved.is_err() && new {
        drop(to);
        let _ = std::fs::remove_file(dest);
    }
    saved
}

/// A file of this device saved where the save dialog said, the same for a
/// chat and a channel: a name the dialog gave without an extension takes
/// the one of `src`, unless a file of that name is there already (the
/// dialog asked only about `dest`), and then `dest` itself, as chosen, is
/// written. The file is written anew, never cloned: it is as old as its
/// saving, whatever the times of the file it was saved from; a picture is
/// saved without its metadata (`write_saved`).
pub async fn save_copy(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    let (src, dest) = (src.to_path_buf(), dest.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let target = with_source_extension(&dest, &src);
        if target != dest {
            match save_into(&src, &target, true) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        save_into(&src, &dest, false)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// A file of the app as a phone's gallery takes it (`for_gallery`).
#[derive(Debug)]
pub struct ForGallery {
    /// The file the gallery copies: the source itself, or its clean copy.
    pub file: std::path::PathBuf,
    /// Its name there, with the extension of what the file is.
    pub name: String,
    /// What the file is, by its bytes.
    pub mime: &'static str,
    /// The folder made for the clean copy: the caller removes it once the
    /// gallery has the file.
    pub made: Option<std::path::PathBuf>,
}

/// The answer to a file a gallery takes none of: no photo or video of a
/// format both phones keep among their pictures.
pub const GALLERY_UNSUPPORTED: &str = "gallery_unsupported";

/// A clean copy left by a saving that never ended goes after this long.
const GALLERY_COPY_KEPT: std::time::Duration = std::time::Duration::from_secs(3600);

/// What the photo libraries of both phones take, told by the first bytes
/// of a file, never by its name: its type and the extensions it goes
/// under (the first one when the name has another). A JPEG, PNG, GIF,
/// WebP or HEIC picture; an MP4 or QuickTime video. Sound in an MP4, an
/// AVIF, a WebM and anything else: `None`.
fn gallery_type(head: &[u8]) -> Option<(&'static str, &'static [&'static str])> {
    if head.starts_with(&[0xFF, 0xD8]) {
        return Some(("image/jpeg", &["jpg", "jpeg"]));
    }
    if head.starts_with(b"\x89PNG") {
        return Some(("image/png", &["png"]));
    }
    if head.starts_with(b"GIF8") {
        return Some(("image/gif", &["gif"]));
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice()) {
        return Some(("image/webp", &["webp"]));
    }
    if head.get(4..8) != Some(b"ftyp".as_slice()) {
        return None;
    }
    match head.get(8..12)? {
        b"heic" | b"heix" | b"mif1" | b"msf1" | b"heif" => Some(("image/heic", &["heic", "heif"])),
        b"avif" | b"avis" | b"M4A " | b"M4B " | b"M4P " | b"F4A " | b"F4B " => None,
        b"qt  " => Some(("video/quicktime", &["mov"])),
        _ => Some(("video/mp4", &["mp4", "m4v"])),
    }
}

/// `name` (what the page offers: the name of the message, a camera's day
/// in it replaced) as a file name with an extension of `takes`; `fallback`
/// when nothing of it is left.
fn gallery_name(name: &str, fallback: &str, takes: &[&str]) -> String {
    let name = crate::descriptor::safe_name(name);
    let name = if name.trim_matches(['.', ' ', '_']).is_empty() { crate::descriptor::safe_name(fallback) } else { name };
    let path = std::path::Path::new(&name);
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    if ext.as_deref().is_some_and(|e| takes.contains(&e)) {
        return name;
    }
    let stem = match ext {
        // Another extension is a wrong one for these bytes: it goes.
        Some(_) => path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        None => name.clone(),
    };
    let stem = stem.trim_end_matches('.');
    format!("{}.{}", if stem.is_empty() { "file" } else { stem }, takes[0])
}

/// The file at `src` as a phone's gallery takes it, under `name` (the
/// file's own without one): refused with `GALLERY_UNSUPPORTED` when it is
/// no photo or video a gallery keeps (`gallery_type`). A picture whose
/// file tells of its shot goes as a clean copy (`saved_clean`), written
/// into a folder of its own in `room` that the caller removes; anything
/// else goes as the file it is, which the gallery only reads. So a saved
/// photo carries no date of its own, and the gallery puts it last: it is
/// as new as its saving. Copies of savings that never ended (the app was
/// closed) go from `room` here, an hour old. It reads and writes: called
/// off the runtime's threads.
pub fn for_gallery(src: &std::path::Path, name: Option<&str>, room: &std::path::Path) -> std::io::Result<ForGallery> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(src)?.take(12).read_to_end(&mut head)?;
    let (mime, takes) = gallery_type(&head).ok_or_else(|| std::io::Error::other(GALLERY_UNSUPPORTED))?;
    let own = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = gallery_name(name.filter(|n| !n.trim().is_empty()).unwrap_or(&own), &own, takes);
    for old in std::fs::read_dir(room).into_iter().flatten().flatten() {
        let stale = old.metadata().and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age > GALLERY_COPY_KEPT));
        if stale {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    let Some(clean) = saved_clean(src) else { return Ok(ForGallery { file: src.to_path_buf(), name, mime, made: None }) };
    let mut salt = [0u8; 8];
    getrandom::fill(&mut salt).map_err(|e| std::io::Error::other(e.to_string()))?;
    let dir = room.join(hex::encode(salt));
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(&name);
    if let Err(e) = std::fs::write(&file, clean) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(ForGallery { file, name, mime, made: Some(dir) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The bytes of a chunk count as they arrive, from 0 at every fetch,
    /// into room made for them at once.
    #[tokio::test]
    async fn an_http_fetch_counts_what_arrives_from_zero_each_time() {
        let server = MockServer::start().await;
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        Mock::given(method("GET")).and(path("/blob")).respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone())).mount(&server).await;
        Mock::given(method("GET")).and(path("/gone")).respond_with(ResponseTemplate::new(404)).mount(&server).await;
        let fetcher = HttpFetcher::inside();
        let url = format!("{}/blob", server.uri());

        let got = AtomicU64::new(12_345);
        let bytes = fetcher.fetch_counted(&url, 1 << 20, &got).await.unwrap().unwrap();
        assert_eq!(bytes, body);
        assert_eq!(got.load(Ordering::SeqCst), body.len() as u64, "from 0, not from what was there");
        assert_eq!(bytes.capacity(), body.len(), "read into room made for it, never grown");
        let again = fetcher.fetch_counted(&url, 1 << 20, &got).await.unwrap().unwrap();
        assert_eq!(again, body);
        assert_eq!(got.load(Ordering::SeqCst), body.len() as u64, "a second fetch counts from 0 again");

        let e = fetcher.fetch_counted(&url, 1000, &got).await.unwrap_err();
        assert!(e.to_string().contains("err.blob_too_large"), "{e}");
        assert_eq!(fetcher.fetch_counted(&format!("{}/gone", server.uri()), 1000, &got).await.unwrap(), None);
    }

    /// The real fetcher asks nothing of a server that is not https on the
    /// open internet: this machine, its network, a plain `http://`.
    #[tokio::test]
    async fn a_server_inside_or_without_tls_is_not_asked() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1u8; 10])).mount(&server).await;
        let port = server.address().port();
        let fetcher = HttpFetcher::new().unwrap();
        let got = AtomicU64::new(0);
        for url in [
            format!("{}/blob", server.uri()),
            format!("https://127.0.0.1:{port}/blob"),
            format!("https://[::1]:{port}/blob"),
            format!("https://localhost:{port}/blob"),
            "https://10.0.0.1/blob".to_string(),
            "https://169.254.169.254/blob".to_string(),
        ] {
            let e = fetcher.fetch_counted(&url, 1000, &got).await.unwrap_err();
            let text = e.to_string();
            assert!(text.contains("preview_not_https") || text.contains("preview_private_host"), "{url}: {text}");
        }
        assert!(server.received_requests().await.unwrap().is_empty(), "nothing reached the server");
    }

    /// The address of a port nothing listens on: a connection is refused.
    fn refused() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    /// Through the real fetcher: a chunk is gone only when every server
    /// answered 404. A server that could not be reached, or that failed
    /// otherwise, may still have it, whatever the others said, and in
    /// either order: the failure is an ordinary one.
    #[tokio::test]
    async fn a_chunk_is_gone_only_when_every_server_says_it_has_none() {
        let empty = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(404)).mount(&empty).await;
        let other = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(404)).mount(&other).await;
        let broken = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(500)).mount(&broken).await;
        let (empty, other, broken, refused) = (empty.uri(), other.uri(), broken.uri(), refused());
        let c = ChunkRef { sha256: "ab".repeat(32), size: 100 };
        let fetcher = HttpFetcher::inside();
        let reason = async |list: &[&String]| {
            let list: Vec<String> = list.iter().map(|s| s.to_string()).collect();
            let e = fetch_chunk(&fetcher, &Servers::new(&list), &c, &AtomicU64::new(0)).await.unwrap_err();
            crate::service::short_reason(&e)
        };

        assert_eq!(reason(&[&empty]).await, "err.gone");
        assert_eq!(reason(&[&empty, &other]).await, "err.gone", "every mirror says so");
        for list in [[&refused, &empty], [&empty, &refused]] {
            let r = reason(&list).await;
            assert!(r != "err.gone" && ["err.not_found", "err.network"].contains(&r.as_str()), "{list:?}: {r}");
        }
        for list in [[&broken, &empty], [&empty, &broken]] {
            let r = reason(&list).await;
            assert!(r != "err.gone" && ["err.not_found", "err.server"].contains(&r.as_str()), "{list:?}: {r}");
        }
        let none = fetch_chunk(&fetcher, &Servers::new(&[]), &c, &AtomicU64::new(0)).await.unwrap_err();
        assert_eq!(crate::service::short_reason(&none), "err.not_found", "no server at all is not proof");
    }

    /// The same bytes under another name: found by their size in the folder
    /// of their hash, and given this name beside them. A file that took the
    /// name meanwhile is never written over: one of the right size is
    /// taken, another one refused.
    #[test]
    fn the_same_bytes_under_another_name_are_found_and_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("f".repeat(64));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("first.png"), b"0123456789").unwrap();
        std::fs::write(folder.join(".copying-1-2"), b"0123456789").unwrap();

        let want = folder.join("second.jpg");
        assert_eq!(under_another_name(&want, 10).as_deref(), Some(want.as_path()));
        assert_eq!(std::fs::read(&want).unwrap(), b"0123456789");
        assert_eq!(under_another_name(&folder.join("x.bin"), 11), None, "no file of that size");

        // A download of the same bytes ended first: its file stays.
        let raced = folder.join("third.gif");
        std::fs::write(&raced, b"9876543210").unwrap();
        assert_eq!(under_another_name(&raced, 10).as_deref(), Some(raced.as_path()));
        assert_eq!(std::fs::read(&raced).unwrap(), b"9876543210", "not written over");
        let short = folder.join("short.gif");
        std::fs::write(&short, b"12").unwrap();
        assert_eq!(under_another_name(&short, 10), None, "a file of another size is no copy");
        assert_eq!(std::fs::read(&short).unwrap(), b"12");

        // Only the copy under way is skipped: nothing else in the folder starts with a dot.
        let lone = dir.path().join("e".repeat(64));
        std::fs::create_dir_all(&lone).unwrap();
        std::fs::write(lone.join(".copying-1-2"), b"0123456789").unwrap();
        assert_eq!(under_another_name(&lone.join("a.png"), 10), None, "a copy under way is no source");
    }

    /// A photo saved out of the app tells nothing of its shot and is as
    /// new as its saving, whatever the age of the file it is saved from;
    /// the file in the app stays as it was. Anything that is no picture
    /// is saved byte for byte, new as well.
    #[tokio::test]
    async fn a_saved_photo_is_new_and_tells_nothing_of_its_shot() {
        const SHOT: &[u8] = b"N 48 51 30 E 2 17 40 2021:03:01 10:00:00 VeydanCam";
        let holds = |bytes: &[u8]| bytes.windows(SHOT.len()).any(|w| w == SHOT);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(400 * 24 * 3600);
        let dir = tempfile::tempdir().unwrap();
        let rgba: Vec<u8> = (0..64u32 * 48).flat_map(|i| [(i % 251) as u8, (i * 7 % 253) as u8, (i % 13) as u8 * 19, 255]).collect();
        let png = messenger_avatar::png_of_rgba(64, 48, &rgba).unwrap();
        let jpeg = messenger_avatar::photo_jpeg(&messenger_avatar::decode(&png).unwrap(), 64, 90);
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0".to_vec();
        tiff.extend(SHOT);
        let mut photo = jpeg[..2].to_vec();
        photo.extend([0xFF, 0xE1]);
        photo.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
        photo.extend(b"Exif\0\0");
        photo.extend(tiff);
        photo.extend(&jpeg[2..]);
        // A video that says the same words: never read as a picture.
        let mut clip = b"\0\0\0\x18ftypmp42".to_vec();
        clip.extend(SHOT);

        for (name, bytes, picture) in [("IMG_20210301_101500.jpg", &photo, true), ("clip.mp4", &clip, false)] {
            let src = dir.path().join(name);
            std::fs::write(&src, bytes).unwrap();
            std::fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();
            // The dialog gave a name without an extension, then one over a file that is there.
            let named = dir.path().join(format!("saved-{picture}"));
            let over = dir.path().join(format!("over-{name}"));
            std::fs::write(&over, b"what was there").unwrap();
            let before = std::time::SystemTime::now() - std::time::Duration::from_secs(5);
            save_copy(&src, &named).await.unwrap();
            save_copy(&src, &over).await.unwrap();
            for saved in [with_source_extension(&named, &src), over] {
                let got = std::fs::read(&saved).unwrap();
                assert_eq!(holds(&got), !picture, "{saved:?}");
                assert_eq!(got == *bytes, !picture, "{saved:?}: a file that is no picture is saved as it is");
                assert!(std::fs::metadata(&saved).unwrap().modified().unwrap() >= before, "{saved:?}: as new as its saving");
                if picture {
                    assert_eq!(messenger_avatar::upright_size(&got), Some((64, 48)), "the same picture");
                    assert!(matches!(crate::strip::clean(&got), crate::strip::Cleaned::Clean));
                }
            }
            assert_eq!(std::fs::read(&src).unwrap(), *bytes, "the file of the app is as it was");
            assert!(std::fs::metadata(&src).unwrap().modified().unwrap() < before);
        }
        // What `write_saved` gives a writer of the platform (a picker's file on Android).
        let mut out = Vec::new();
        write_saved(&dir.path().join("IMG_20210301_101500.jpg"), &mut out).unwrap();
        assert!(!out.is_empty() && !holds(&out));
        assert!(write_saved(&dir.path().join("none.jpg"), &mut out).is_err());
    }

    /// What goes into a phone's gallery: a photo or a video told by its
    /// bytes, under a name with the extension of what it is; a photo whose
    /// file tells of its shot as a clean copy in a folder of its own, a
    /// clean one and a video as the file itself. Anything else is refused.
    #[test]
    fn a_photo_goes_to_the_gallery_clean_and_under_the_name_of_what_it_is() {
        const SHOT: &[u8] = b"N 48 51 30 E 2 17 40 2021:03:01 10:00:00 VeydanCam";
        let holds = |bytes: &[u8]| bytes.windows(SHOT.len()).any(|w| w == SHOT);
        let dir = tempfile::tempdir().unwrap();
        let room = dir.path().join("gallery");
        let rgba: Vec<u8> = (0..64u32 * 48).flat_map(|i| [(i % 251) as u8, (i * 7 % 253) as u8, (i % 13) as u8 * 19, 255]).collect();
        let png = messenger_avatar::png_of_rgba(64, 48, &rgba).unwrap();
        let jpeg = messenger_avatar::photo_jpeg(&messenger_avatar::decode(&png).unwrap(), 64, 90);
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0".to_vec();
        tiff.extend(SHOT);
        let mut photo = jpeg[..2].to_vec();
        photo.extend([0xFF, 0xE1]);
        photo.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
        photo.extend(b"Exif\0\0");
        photo.extend(tiff);
        photo.extend(&jpeg[2..]);

        // A camera's photo kept under a name that says nothing of its type.
        let src = dir.path().join("IMG_20210301_101500");
        std::fs::write(&src, &photo).unwrap();
        let got = for_gallery(&src, Some("IMG_20261224_120000.png"), &room).unwrap();
        assert_eq!((got.name.as_str(), got.mime), ("IMG_20261224_120000.jpg", "image/jpeg"), "the extension of the bytes");
        let made = got.made.clone().expect("a clean copy in a folder of its own");
        assert!(got.file.starts_with(&made) && made.starts_with(&room));
        assert!(!holds(&std::fs::read(&got.file).unwrap()));
        assert_eq!(std::fs::read(&src).unwrap(), photo, "the file of the app is as it was");
        // Without a name from the page: the file's own, with its extension.
        let own = for_gallery(&src, None, &room).unwrap();
        assert_eq!(own.name, "IMG_20210301_101500.jpg");
        assert_ne!(own.made, got.made, "each saving has its folder");

        // Nothing to take out: the file itself, nothing written.
        let clean = dir.path().join("clean.jpeg");
        std::fs::write(&clean, &jpeg).unwrap();
        let got = for_gallery(&clean, Some("  "), &room).unwrap();
        assert_eq!((got.file.as_path(), got.name.as_str(), got.made.is_none()), (clean.as_path(), "clean.jpeg", true));

        // Videos, by their boxes; never read whole, never copied.
        for (brand, name, want, mime) in [(b"isom", "clip.mp4", "clip.mp4", "video/mp4"), (b"qt  ", "clip.mp4", "clip.mov", "video/quicktime"), (b"mp42", "VID", "VID.mp4", "video/mp4")] {
            let file = dir.path().join("video");
            let mut bytes = b"\0\0\0\x18ftyp".to_vec();
            bytes.extend(brand);
            bytes.extend(SHOT);
            std::fs::write(&file, &bytes).unwrap();
            let got = for_gallery(&file, Some(name), &room).unwrap();
            assert_eq!((got.file.as_path(), got.name.as_str(), got.mime, got.made.is_none()), (file.as_path(), want, mime, true));
        }

        // No photo and no video of a gallery: sound in an MP4, an AVIF, a text.
        for bytes in [b"\0\0\0\x18ftypM4A \0\0".as_slice(), b"\0\0\0\x18ftypavif\0\0", b"plain text", b""] {
            let file = dir.path().join("other.mp4");
            std::fs::write(&file, bytes).unwrap();
            assert_eq!(for_gallery(&file, None, &room).unwrap_err().to_string(), GALLERY_UNSUPPORTED);
        }
        assert!(for_gallery(&dir.path().join("none.jpg"), None, &room).is_err());

        // A copy left by a saving that never ended goes with the next one.
        let left = room.join("left");
        std::fs::create_dir_all(&left).unwrap();
        let old = std::time::SystemTime::now() - GALLERY_COPY_KEPT - std::time::Duration::from_secs(60);
        std::fs::File::open(&left).unwrap().set_modified(old).unwrap();
        for_gallery(&clean, None, &room).unwrap();
        assert!(!left.exists() && made.exists(), "only what is an hour old");
    }
}
