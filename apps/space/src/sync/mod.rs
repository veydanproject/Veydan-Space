// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What of the sync of Space is still this crate's: the files of browser
//! profiles through a handler of their own, and the tests of the cycle of
//! Space as a whole. The cycle is `veydan_sync_host`; notes bring their
//! handlers in `veydan_notes`, browser takes these along when it moves.
//!
//! - `profile_files` — Firefox profile directories: lease + file snapshots
//! - `state`         — the sync positions of profile files and what browser adds to the status

#[cfg(all(test, desktop))]
mod collect_tests;
#[cfg(all(test, desktop))]
mod compat_tests;
#[cfg(test)]
mod golden;
#[cfg(all(test, desktop))]
mod join_tests;
#[cfg(desktop)]
pub(crate) mod profile_files;
#[cfg(all(test, desktop))]
mod registries_tests;
#[cfg(test)]
mod rows_tests;
pub(crate) mod state;

#[cfg(desktop)]
pub(crate) use veydan_sync_host::{
    blob_gone, config, emit_progress, open_engine, progress_pct, SyncManager,
};
#[cfg(desktop)]
pub(crate) use veydan_sync_host::{debug_on, trace, trigger_cycle, EVENT_CHANGED};

#[cfg(desktop)]
use crate::error::{AppError, CmdResult};
#[cfg(desktop)]
use tauri::{AppHandle, Manager};
#[cfg(desktop)]
use veydan_core::Core;

#[cfg(desktop)]
pub const ERR_PROFILE_IN_USE: &str = "profile_in_use";
/// Another device holds the profile and none of its files came here.
#[cfg(desktop)]
pub const ERR_PROFILE_FILES_ELSEWHERE: &str = "profile_files_elsewhere";

/// Sync is on, a vault is joined and profile files are included.
#[cfg(desktop)]
async fn profile_files_active(core: &Core) -> bool {
    config::load_config(&core.db).await.profile_files && veydan_sync_host::vault_active(core).await
}

/// Before the browser starts: refuse a profile leased elsewhere (unless
/// forced; `ERR_PROFILE_FILES_ELSEWHERE` when it would start empty here),
/// apply a snapshot that waited, take the lease. Called by the launch with the
/// lock of the profile's files held (`BrowserState::files`), so the snapshot
/// that waited is never applied beside a cycle that applies or collects the
/// same profile. `applying` runs before that snapshot is downloaded.
#[cfg(desktop)]
pub async fn before_profile_launch(
    app: &AppHandle,
    profile_id: &str,
    force: bool,
    applying: impl FnOnce(),
) -> CmdResult<()> {
    let core = app.state::<Core>();
    let sync = app.state::<SyncManager>();
    if !veydan_sync_host::vault_active(&core).await {
        return Ok(());
    }
    if !force {
        if let Some((_, name)) = profile_files::foreign_lease(&core, profile_id).await? {
            let code = if profile_files::starts_empty(&core, profile_id).await? {
                ERR_PROFILE_FILES_ELSEWHERE
            } else {
                ERR_PROFILE_IN_USE
            };
            return Err(AppError::other(format!("{code}:{name}")));
        }
        if profile_files_active(&core).await
            && profile_files::has_pending(&core, profile_id).await?
        {
            applying();
            let engine = open_engine(&core).await?;
            profile_files::apply_pending(&engine, &core, &sync, app, profile_id).await?;
        }
    }
    profile_files::acquire_lease(&core, profile_id).await?;
    trigger_cycle(app, "profile-launch");
    Ok(())
}

/// After the browser exited: mark files dirty, release the lease, sync soon.
/// Under the lock of the profile's files: a collect or an apply of them that
/// loaded the state of the profile does not save it back over the mark.
#[cfg(desktop)]
pub async fn on_profile_stopped(app: &AppHandle, profile_id: &str) {
    let core = app.state::<Core>();
    if !veydan_sync_host::vault_active(&core).await {
        return;
    }
    let _files = app
        .state::<crate::browser::BrowserState>()
        .files
        .lock(profile_id)
        .await;
    if let Err(e) = profile_files::on_profile_stopped(&core, profile_id).await {
        eprintln!("sync: {e}");
    }
    trigger_cycle(app, "profile-stop");
}
