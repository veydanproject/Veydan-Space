// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Commands of the phone's side (Kotlin on Android, Swift on iOS). The web
// page never calls them: the app's Rust code does. They are listed because
// the plugin build wants the list.
const COMMANDS: &[&str] = &[
    "access",
    "request",
    "recent",
    "albums",
    "thumb",
    "readable",
    "camera",
    "capture",
    "forget_capture",
    "pick_system",
    "convert",
    "share_text",
    "save_picture",
    "save_media",
    "frame",
    // A video written anew at the level of a sending (both phones).
    "video_probe",
    "video_transcode",
    "video_progress",
    "video_cancel",
    // iOS only: an item of the grid written out as a file to import.
    "export",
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
