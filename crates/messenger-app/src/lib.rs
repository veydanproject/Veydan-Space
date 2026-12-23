// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The messenger: the adapter between a product and the messenger crates.
//!
//! The messenger knows nothing of the product it runs in. What it takes from
//! the host goes through the services of the shell (`veydan_shell::Shell`:
//! the product, the unread count, the main window, picked files, the camera
//! and the microphone) and through the lock (`veydan_lock::Lock`: the box
//! `messenger` and its events); its data is the folder `messenger/` of the
//! data directory. The shell switches it on and off (`Module::start`,
//! `Module::stop`): off, the runtime is shut down and holds no connection.
//! What it offers other modules goes through the seams of the shell
//! (`cloud_seams`: signing, service notes and the cards of the vcloud bot;
//! `net_lend`: its relays and the identity at work, for the channels).

#[cfg(test)]
mod command_futures;
pub mod cloud_seams;
/// The messenger's side of the linking of devices (the seam `DeviceLink`).
pub mod cloud_link;
/// The service notes of the module cloud to and from the contacts, and its seam `Contacts`.
pub mod cloud_notes;
pub mod pq_account;
mod commands;
mod manifest_bridge;
mod media_server;
/// The messenger's relays and identity lent to the module `communities`.
mod net_lend;
/// The archive of the conversation in the sync storage: the handler of its entities.
pub mod sync;

pub use commands::MessengerState;
pub use sync::{ArchiveRuntime, ArchiveStatus, ArchiveStore, ArchiveSync};

use std::path::PathBuf;
use tauri::{Manager, Runtime};
use veydan_core::{AppError, BoxFuture, Core};
use veydan_shell::{BackupPart, BackupPath, Module, SetupResult};

pub fn module() -> Module {
    Module {
        start: Some(start),
        stop: Some(stop),
        backup: Some(backup()),
        // The archive of the conversation: its entities and their positions
        // in the data file (internal/platform-spec.md 9.6).
        schema: Some(sync::SCHEMA),
        sync: Some(sync::register),
        ..veydan_shell::module! {
            id: "messenger",
            setup: setup,
            commands: [
                commands::messenger_status,
                sync::messenger_archive_status,
                commands::messenger_set_enabled,
                commands::messenger_identity_get,
                commands::messenger_identity_create,
                commands::messenger_identity_import,
                commands::messenger_identity_export,
                commands::messenger_identity_delete,
                commands::pq::messenger_identity_import_backup,
                commands::pq::messenger_pq_status,
                commands::pq::messenger_pq_enable,
                commands::pq::messenger_pq_reset,
                commands::pq::messenger_pq_take_backup,
                commands::pq::messenger_pq_backup_kept,
                commands::pq::messenger_pq_chat_mark,
                commands::pq::messenger_pq_group_mark,
                commands::pq::messenger_pq_key_changes,
                commands::pq::messenger_pq_peer,
                commands::pq::messenger_pq_verify,
                commands::pq::messenger_pq_unverify,
                commands::messenger_relays_list,
                commands::messenger_relays_add,
                commands::messenger_relays_remove,
                commands::messenger_relays_set_enabled,
                commands::messenger_relays_set_silent,
                commands::messenger_manifest_info,
                commands::messenger_manifest_set_region,
                commands::messenger_servers_use_veydan,
                commands::messenger_servers_use_own,
                commands::messenger_server_remove,
                commands::messenger_server_preview,
                commands::messenger_server_accept,
                commands::messenger_server_join,
                commands::messenger_contact_open_private,
                commands::messenger_private_link_qr,
                commands::messenger_servers_private,
                commands::messenger_manifest_refresh,
                commands::messenger_net_status,
                commands::messenger_net_set_mode,
                commands::messenger_net_check,
                commands::messenger_net_bridge_add,
                commands::messenger_net_bridge_remove,
                commands::messenger_net_offer_dismiss,
                commands::push::messenger_push_status,
                commands::push::messenger_push_set_enabled,
                commands::push::messenger_push_mark_offered,
                commands::push::messenger_push_set_server,
                commands::push::messenger_push_set_prefs,
                commands::push::messenger_push_refresh,
                commands::push::messenger_push_tickets,
                commands::push::messenger_push_ticket_revoke,
                commands::push::messenger_push_test,
                commands::push::messenger_push_take_tap,
                commands::push::messenger_push_clear,
                commands::push::messenger_push_open_settings,
                #[cfg(desktop)]
                commands::desktop_notify::messenger_desktop_notify_get,
                #[cfg(desktop)]
                commands::desktop_notify::messenger_desktop_notify_set,
                #[cfg(desktop)]
                commands::desktop_notify::messenger_desktop_notify_test,
                #[cfg(desktop)]
                commands::desktop_notify::messenger_notice_words,
                #[cfg(desktop)]
                commands::desktop_notify::messenger_desktop_notify_keep_running,
                commands::push::messenger_notify_get,
                commands::push::messenger_notify_set,
                #[cfg(mobile)]
                commands::call_android::messenger_call_debug_ring,
                #[cfg(mobile)]
                commands::call_android::messenger_call_audio_route,
                #[cfg(mobile)]
                commands::call_android::messenger_call_camera,
                commands::calls::messenger_call_start,
                commands::calls::messenger_call_accept,
                commands::calls::messenger_call_decline,
                commands::calls::messenger_call_end,
                commands::calls::messenger_call_mute,
                commands::calls::messenger_call_set_video,
                commands::calls::messenger_call_switch_camera,
                commands::calls::messenger_call_list_cameras,
                #[cfg(desktop)]
                commands::calls::messenger_call_list_screens,
                #[cfg(desktop)]
                commands::calls::messenger_call_share_screen,
                commands::calls::messenger_call_set_video_quality,
                commands::calls::messenger_call_video_subscribe,
                commands::calls::messenger_call_video_ack,
                commands::calls::messenger_call_video_unsubscribe,
                commands::calls::messenger_call_set_policy,
                commands::calls::messenger_call_set_nodes,
                commands::calls::messenger_call_nodes_list,
                commands::calls::messenger_call_nodes_add,
                commands::calls::messenger_call_nodes_remove,
                commands::calls::messenger_call_nodes_set_trust,
                commands::calls::messenger_call_nodes_refresh,
                commands::calls::messenger_call_history,
                commands::calls::messenger_call_history_hide,
                commands::calls::messenger_call_history_clear,
                commands::calls::messenger_calls_missed,
                commands::calls::messenger_calls_mark_seen,
                commands::calls::messenger_call_get_state,
                commands::calls::messenger_call_set_incoming,
                commands::calls::messenger_call_network_changed,
                commands::calls::messenger_group_call_start,
                commands::calls::messenger_group_call_join,
                commands::calls::messenger_group_call_leave,
                commands::calls::messenger_group_call_mute,
                commands::calls::messenger_group_call_set_video,
                commands::calls::messenger_group_call_switch_camera,
                commands::calls::messenger_group_call_set_layer,
                commands::calls::messenger_group_call_get_state,
                commands::calls::messenger_group_call_video_subscribe,
                commands::messenger_privacy_get,
                commands::messenger_privacy_set,
                commands::messenger_presence_list,
                commands::messenger_presence_foreground,
                commands::messenger_focus,
                commands::messenger_dm_send_text,
                commands::messenger_chats_list,
                commands::messenger_chat_open,
                commands::messenger_chat_messages,
                commands::messenger_search_messages,
                commands::messenger_search_chats,
                commands::messenger_chat_shared_counts,
                commands::messenger_chat_shared,
                commands::messenger_chat_mark_read,
                commands::messenger_chat_set_pinned,
                commands::messenger_chat_set_archived,
                commands::messenger_chat_set_muted,
                commands::messenger_chat_delete,
                commands::messenger_dm_edit,
                commands::messenger_dm_react,
                commands::messenger_press,
                commands::messenger_emoji_used,
                commands::messenger_emoji_top,
                commands::messenger_dm_delete,
                commands::messenger_dm_retry,
                commands::messenger_forward,
                commands::messenger_dm_relation,
                commands::messenger_dm_action,
                commands::messenger_dm_blocked,
                commands::moderation::messenger_moderation_requests,
                commands::moderation::messenger_moderation_request_act,
                commands::moderation::messenger_moderation_requests_count,
                commands::moderation::messenger_moderation_dm_settings,
                commands::moderation::messenger_moderation_dm_settings_set,
                commands::moderation::messenger_moderation_group_queue,
                commands::moderation::messenger_moderation_group_mod,
                commands::moderation::messenger_moderation_group_log,
                commands::moderation::messenger_moderation_group_settings,
                commands::moderation::messenger_moderation_group_settings_set,
                commands::moderation::messenger_moderation_group_inherit,
                commands::moderation::messenger_moderation_invite_create,
                commands::moderation::messenger_moderation_invite_list,
                commands::moderation::messenger_moderation_invite_revoke,
                commands::moderation::messenger_moderation_invite_status,
                commands::moderation::messenger_contact_link_qr,
                commands::moderation::messenger_moderation_blocked,
                commands::report::messenger_report_send,
                commands::bug::messenger_bug_send,
                commands::bug::messenger_net_diagnose,
                commands::messenger_groups_list,
                commands::messenger_group_get,
                commands::messenger_group_create,
                commands::messenger_group_invite,
                commands::messenger_group_invites,
                commands::messenger_group_answer_invite,
                commands::messenger_group_open_link,
                commands::messenger_group_answer_request,
                commands::messenger_group_act,
                commands::messenger_group_avatar_remove,
                commands::messenger_group_avatar_set,
                commands::messenger_group_rotate_link,
                commands::messenger_group_link_qr,
                commands::messenger_links_inspect,
                commands::messenger_link_incoming,
                commands::messenger_contact_link,
                commands::messenger_link_preview,
                commands::messenger_group_forget,
                commands::messenger_group_history,
                commands::messenger_dm_history,
                commands::messenger_media_servers,
                commands::messenger_media_server_put,
                commands::messenger_media_server_remove,
                commands::messenger_media_server_set_enabled,
                commands::messenger_media_server_check,
                commands::messenger_dm_send_file,
                commands::messenger_media_import,
                commands::messenger_video_plan,
                commands::messenger_photo_plan,
                commands::messenger_photo_forget,
                commands::gallery::messenger_gallery_access,
                commands::gallery::messenger_gallery_request,
                commands::gallery::messenger_gallery_recent,
                commands::gallery::messenger_gallery_albums,
                commands::gallery::messenger_gallery_thumb,
                commands::gallery::messenger_media_frame,
                commands::gallery::messenger_gallery_forget_thumbs,
                commands::gallery::messenger_gallery_readable,
                commands::gallery::messenger_gallery_camera,
                commands::gallery::messenger_gallery_capture,
                commands::gallery::messenger_gallery_pick,
                commands::gallery::messenger_gallery_save_picture,
                commands::gallery::messenger_media_save_gallery,
                commands::share_out::messenger_share_out,
                commands::messenger_media_import_bytes,
                commands::messenger_clipboard_paste,
                commands::messenger_media_download,
                commands::messenger_media_foreign_server,
                commands::messenger_media_transfer,
                commands::messenger_media_transfers,
                commands::messenger_media_retry_failed,
                commands::messenger_media_pause,
                commands::messenger_media_resume,
                commands::messenger_media_cancel,
                commands::messenger_media_save_as,
                commands::messenger_media_data_url,
                commands::messenger_media_local_path,
                commands::messenger_media_url,
                commands::messenger_open_url,
                commands::messenger_media_open,
                commands::messenger_dm_send_recording,
                commands::messenger_media_grant_access,
                commands::messenger_profile_get,
                commands::messenger_profile_request,
                commands::messenger_profile_own_get,
                commands::messenger_profile_own_set,
                commands::messenger_social_platforms,
                commands::messenger_bio_parse,
                commands::messenger_avatar_prepare,
                commands::messenger_avatar_set,
                commands::messenger_avatar_remove,
                commands::messenger_avatar_cached,
                commands::messenger_own_private_get,
                commands::messenger_own_private_set,
                commands::messenger_ui_prefs_get,
                commands::messenger_ui_prefs_set,
                commands::messenger_drafts_get,
                commands::messenger_draft_set,
                commands::messenger_contact_private_get,
                commands::messenger_card_send,
                commands::messenger_card_accept,
                commands::messenger_nip05_verify,
                commands::messenger_contacts_list,
                commands::messenger_contacts_add,
                commands::messenger_contacts_update,
                commands::messenger_contacts_remove,
                commands::messenger_contacts_set_followed,
            ],
        }
    }
}

fn setup(app: &mut tauri::App) -> SetupResult {
    // Two rustls providers are linked (host: aws-lc-rs, nostr-sdk: ring).
    // The host's one for the whole process before the runtime makes a TLS
    // handshake, the hybrid post-quantum key exchange first: the shell has
    // installed it already, and then this changes nothing.
    client_tls::install_default();
    eprintln!("{}", client_tls::default_line("messenger"));
    debug_assert!(client_tls::default_is_hybrid_first(), "the default TLS provider of the process offers X25519MLKEM768 first");
    // Push notifications of the messenger (FCM on Android, APNs on iOS);
    // see commands/push.rs. The messenger's start already talks to the plugin.
    #[cfg(mobile)]
    app.handle().plugin(tauri_plugin_veydan_push::init())?;
    // The phone's side of a call; see commands/call_android.rs.
    #[cfg(mobile)]
    app.handle().plugin(tauri_plugin_veydan_call::init())?;
    // The phone's gallery in the sheet of the paperclip; see commands/gallery.rs.
    #[cfg(mobile)]
    app.handle().plugin(tauri_plugin_veydan_media::init())?;
    // The steps of the setup on a phone, in the system log: the lab reads
    // where a start that shows nothing stopped (the simulator has no watchdog).
    #[cfg(mobile)]
    eprintln!("messenger setup: the plugins are registered");
    let core = app.state::<Core>();
    // The switch is the shell's now: the old setting goes.
    tauri::async_runtime::block_on(veydan_core::settings::delete(
        &core.db,
        commands::OLD_ENABLED_KEY,
    ))?;
    #[cfg(mobile)]
    eprintln!("messenger setup: the old setting is gone");
    app.manage(MessengerState::new(app.handle().clone(), &core.app_data_dir));
    // What the handler of the archive keeps between cycles (sync/mod.rs),
    // and its ear for the storage leaving.
    app.manage(sync::ArchiveSync::default());
    sync::watch_storage(app.handle());
    #[cfg(mobile)]
    eprintln!("messenger setup: the state is made");
    // The phone's decoder of HEIC, for the photos of chats and of channels (commands/gallery.rs).
    commands::gallery::offer_decoder(app.handle());
    commands::gallery::offer_transcoder(app.handle());
    #[cfg(mobile)]
    eprintln!("messenger setup: the decoder is offered");
    let media_server = media_server::MediaServer::default();
    app.manage(media_server.clone());
    // The same server for the files of the channels (media_server.rs).
    let urls: std::sync::Arc<dyn veydan_shell::seams::MediaUrls> = std::sync::Arc::new(media_server);
    veydan_shell::seams::provide(app.handle(), urls);
    #[cfg(mobile)]
    eprintln!("messenger setup: the media server is up");
    // Signing, service notes and the cards of the vcloud bot, for the module
    // cloud (cloud_seams.rs).
    cloud_seams::offer(app.handle());
    // The relays and the identity at work, for the channels (net_lend.rs).
    net_lend::offer(app.handle());
    // The manifest alone through a bridge, for the shell under the screen of
    // a block (manifest_bridge.rs).
    manifest_bridge::offer(
        app.handle(),
        commands::config_at(core.app_data_dir.join(commands::DATA_SUBDIR)),
    );
    #[cfg(mobile)]
    eprintln!("messenger setup: done");
    Ok(())
}

/// The module is switched on, or the app started with it on: the runtime
/// starts. A runtime that fails to start leaves the app running.
fn start(app: tauri::AppHandle) -> BoxFuture<'static, Result<(), AppError>> {
    Box::pin(async move { app.state::<MessengerState>().start().await })
}

/// The module is switched off, or the app quits: the runtime stops, and the
/// notifications of the messenger go with it.
fn stop(app: tauri::AppHandle) -> BoxFuture<'static, Result<(), AppError>> {
    Box::pin(async move {
        app.state::<MessengerState>().stop().await;
        Ok(())
    })
}

/// What a backup takes of the messenger, on any runtime; `module()` holds
/// it on the app's: its folder as a whole — the database, media and avatars
/// of `messenger/`.
pub fn backup<R: Runtime>() -> BackupPart<R> {
    BackupPart {
        paths: |_app| vec![messenger_dir()],
    }
}

/// The folder of the messenger, relative to the data directory.
fn messenger_dir() -> BackupPath {
    BackupPath {
        name: "messenger",
        path: PathBuf::from(commands::DATA_SUBDIR),
        external: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The messenger keeps its data in one folder of the data directory, and
    /// a backup takes that folder whole.
    #[test]
    fn a_backup_takes_the_folder_of_the_messenger_as_a_whole() {
        let module = module();
        assert_eq!(module.id, "messenger");
        assert_eq!(module.id, commands::MODULE_ID);
        assert!(module.backup.is_some());
        assert_eq!(
            messenger_dir(),
            BackupPath {
                name: "messenger",
                path: PathBuf::from("messenger"),
                external: false,
            }
        );
    }
}
