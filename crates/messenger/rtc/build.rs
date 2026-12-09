// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The test binaries of this crate on macOS and iOS link libwebrtc.a with
//! `-ObjC`, as the products do (`veydan_build_cfg::darwin_webrtc_objc()`,
//! vendor/webrtc-sys/PATCH.md): without it the linker drops the Objective-C
//! categories of the archive, and a test dies before `main` in the static
//! initializer of RTCH264ProfileLevelId.mm (`+[NSString
//! stringForStdString:]` unrecognized, abort).

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "macos" || os == "ios" {
        println!("cargo:rustc-link-arg-tests=-ObjC");
    }
}
