// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Encrypted blobs.
//!
//! A file is split into chunks, every chunk is encrypted with AES-256-GCM
//! under a fresh per-file key and stored on a blob server under the
//! SHA-256 of its ciphertext. Servers see opaque blobs named by their own
//! hash; the key travels only inside the end-to-end encrypted message.
//!
//! - `crypto`: key material, per-chunk nonces, chunk encryption.
//! - `descriptor`: what the message carries so the peer can fetch and open
//!   the file (our own format, versioned).
//! - `sigv4`: AWS Signature V4, enough for S3-compatible object storage.
//! - `backend`: `BlobBackend` with S3 (the default) and Blossom.
//! - `upload` / `download`: several chunks at once, with resume.
//! - `prepare`: a photo made smaller, its size, the preview the message
//!   carries, the frame of a video.
//! - `strip`: a picture without what its file tells of the shot (where,
//!   when, with what), its pixels untouched: for a photo that goes as it
//!   is, and for a picture saved out of the app.
//! - `common`: a picked photo of a format not every client shows (HEIC)
//!   written anew as a JPEG by the platform's decoder.
//! - `control`: pause, cancel and "retry now" of a running transfer.
//! - `progress`: stages, counts, speed and the events the host sees.
//! - `reuse`: the same file sent again as the chunks the servers hold.
//! - `runs`: a run as another process with the same data folder sees it.
//! - `service`: configured servers, the transfer table, scheduling.
//! - `webm`: the `AlphaMode` of a WebM without alpha put to 0 (a circle
//!   of Android on Linux).
//!
//! Shared by chats, groups and the channels of communities; nothing here
//! knows about chats.

pub mod backend;
pub mod common;
pub mod control;
pub mod crypto;
pub mod descriptor;
pub mod download;
pub mod prepare;
pub mod progress;
pub mod reuse;
pub mod runs;
pub mod service;
pub mod sigv4;
pub mod strip;
pub mod upload;
pub mod video;
pub mod webm;

pub use backend::{BlobBackend, BlossomBackend, MemoryBackend, S3Backend, S3Config};
pub use descriptor::{ChunkRef, MediaDescriptor, MediaKind};
pub use progress::{Progress, ProgressSink, TransferStage};
pub use service::{Cancelled, ChunkTypes, MediaServerInput, MediaServerView, MediaService, Paused, PublicBlob, Publishing, Recovered, TransferView};
