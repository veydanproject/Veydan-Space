// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Shared on every platform
pub mod demo;

// Desktop only: browser profiles, proxies, SSH/SFTP, backups
#[cfg(desktop)]
pub mod backup;
#[cfg(desktop)]
pub mod camoufox;
#[cfg(desktop)]
pub mod fs;
#[cfg(desktop)]
pub(crate) mod fs_guard;
#[cfg(desktop)]
pub mod profiles;
#[cfg(desktop)]
pub mod proxies;
#[cfg(desktop)]
pub mod sftp;
#[cfg(desktop)]
pub mod ssh;
#[cfg(desktop)]
pub mod ssh_keys;
#[cfg(desktop)]
pub mod transfer;
#[cfg(desktop)]
pub mod workspaces;
