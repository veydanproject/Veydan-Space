// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The two answers to profile files that diverged between devices, logic
//! of the browser under the `sync_` prefix (spec, section 22), and where
//! the files of the profiles stand.

use crate::browser::BrowserState;
use crate::error::CmdResult;
use crate::sync::profile_files;
use tauri::{AppHandle, Emitter};
use veydan_core::Core;
use veydan_sync_host::{open_engine, status, trigger_cycle, SyncManager, SyncStatus, EVENT_STATUS};

/// Conflict choice for profile files: replace local files with the remote snapshot.
#[tauri::command]
pub async fn sync_profile_files_take_remote(
    profile_id: String,
    app: AppHandle,
    core: tauri::State<'_, Core>,
    sync: tauri::State<'_, SyncManager>,
    browser: tauri::State<'_, BrowserState>,
) -> CmdResult<SyncStatus> {
    let engine = open_engine(&core).await?;
    profile_files::take_remote(&engine, &core, &sync, &browser, &app, &profile_id).await?;
    let _ = app.emit(EVENT_STATUS, ());
    status(&core, &sync).await
}

/// Conflict choice for profile files: keep local files and publish them.
#[tauri::command]
pub async fn sync_profile_files_push_mine(
    profile_id: String,
    app: AppHandle,
    core: tauri::State<'_, Core>,
    sync: tauri::State<'_, SyncManager>,
) -> CmdResult<SyncStatus> {
    profile_files::push_mine(&core, &profile_id).await?;
    trigger_cycle(&app, "profile-push");
    status(&core, &sync).await
}

/// The profiles whose files are not out from here (sending, open, failed)
/// or not here (another device holds them): for their badges.
#[tauri::command]
pub async fn profiles_files_status(
    core: tauri::State<'_, Core>,
    browser: tauri::State<'_, BrowserState>,
) -> CmdResult<Vec<profile_files::FilesStatus>> {
    profile_files::files_status(&core, &browser.unsent).await
}
