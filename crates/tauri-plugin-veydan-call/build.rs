// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Commands of the phone's side (Kotlin on Android, Swift on iOS). The web
// page never calls them: the app's Rust code does. They are listed because
// the plugin build wants the list.
const COMMANDS: &[&str] = &[
    "show_incoming",
    "dismiss_incoming",
    "show_group_call",
    "dismiss_group_call",
    "start_ongoing",
    "stop",
    "set_audio_route",
    "list_audio_routes",
    "keep_awake",
    "start_camera",
    "stop_camera",
    "switch_camera",
    "camera_stats",
    "request_permission",
    "take_actions",
    // iOS only: the VoIP pushes of PushKit (VoipPushes.swift).
    "get_voip_token",
    "take_voip_pushes",
    "voip_ring",
    "voip_end",
    "register_listener",
    "remove_listener",
];

fn main() {
    veydan_build_cfg::windows_test_manifest();
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        // The Swift package; tauri-plugin copies the Tauri API beside it
        // (`.tauri/tauri-api`, which ios/Package.swift names) and links it
        // when the target is iOS and the build runs on a Mac.
        .ios_path("ios")
        .build();
}
