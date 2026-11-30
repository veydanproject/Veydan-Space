#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
#
# The iOS app of a product (internal/platform-spec.md 13.6):
#   scripts/ios/build.sh [product] simulator         # a debug .app for the simulator of Apple silicon
#   scripts/ios/build.sh [product] device-unsigned   # a release .ipa for the phone, not signed:
#                                                    # the owner signs it with his key, or the lab does (device-signed)
#   scripts/ios/build.sh [product] device-inspect    # the same, with the web inspector of the webview on
#                                                    # (the feature devtools): tests on the phone through Safari or pymobiledevice3
#   scripts/ios/build.sh [product] device-signed     # a release .ipa signed and exported as EXPORT_METHOD
#                                                    # (release-testing by default; app-store-connect for TestFlight)
#                                                    # with the Apple variables the CLI reads (13.6)
# The product is space when none is given. Arguments after the mode go to
# `tauri ios build`. What is built lands in release-assets/ios/, named for
# a release (Veydan_5.2.0_ios-arm64-unsigned.ipa).
#
# Each product builds into data/target-ios/<product>, as Android does
# (scripts/android/apk.sh). gen/apple/build is removed first: the CLI of
# this version fails a second build of the simulator over the first one
# ("failed to rename app: Directory not empty").
set -euo pipefail

case "${1:-}" in
  simulator | device-unsigned | device-inspect | device-signed) PRODUCT_ARG=space ;;
  *) PRODUCT_ARG="${1:-}"; shift || true ;;
esac
MODE="${1:-}"
case "$MODE" in
  simulator | device-unsigned | device-inspect | device-signed) ;;
  *) echo ">> usage: build.sh [product] simulator|device-unsigned|device-inspect|device-signed [tauri ios build arguments]"; exit 1 ;;
esac
shift

IOS_SCRIPTS_DIR="$(cd "$(dirname "$0")" && pwd)"
source "$IOS_SCRIPTS_DIR/env.sh"
cd "$ROOT_DIR"
source "$ROOT_DIR/scripts/product.sh"
product_env "$PRODUCT_ARG"
GEN_APPLE="$APP_DIR/gen/apple"
if [ ! -d "$GEN_APPLE" ]; then
  echo ">> $GEN_APPLE is missing: create it once with scripts/ios/init.sh $PRODUCT"
  exit 1
fi
export CARGO_TARGET_DIR="$ROOT_DIR/data/target-ios/$PRODUCT"
tauri_cli_ready

# The name of the app as Xcode writes it: productName of the iOS config
# (tauri.ios.conf.json), the product's otherwise.
APP_NAME="$(node -e '
  const fs = require("fs"), p = process.argv[1];
  const c = (f) => fs.existsSync(f) ? JSON.parse(fs.readFileSync(f, "utf8")).productName : undefined;
  console.log(c(p + "/tauri.ios.conf.json") || c(p + "/tauri.conf.json"));' "$APP_DIR")"
ASSET_NAME="$(printf '%s' "$APP_NAME" | tr ' ' '.')"
OUT="$ROOT_DIR/release-assets/ios"
mkdir -p "$OUT"
rm -rf "$GEN_APPLE/build"

echo ">> Building $PRODUCT for iOS ($MODE) into data/target-ios/$PRODUCT"
case "$MODE" in
  simulator)
    "$TAURI_CLI" ios build --target aarch64-sim --debug "$@"
    app="$(find "$GEN_APPLE/build" -type d -name "*.app" -path "*sim*" -print -quit)"
    [ -n "$app" ] || app="$(find "$GEN_APPLE/build" -type d -name "*.app" -print -quit)"
    [ -n "$app" ] || { echo ">> no .app under $GEN_APPLE/build"; find "$GEN_APPLE/build" -maxdepth 3 | head -n 40; exit 1; }
    zip_name="${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64-sim.app.zip"
    (cd "$(dirname "$app")" && rm -f "$OUT/$zip_name" && zip -qry "$OUT/$zip_name" "$(basename "$app")")
    echo "$app" > "$OUT/.app-path"
    echo ">> simulator app: $OUT/$zip_name"
    ;;
  device-unsigned)
    # xcodebuild archives with CODE_SIGNING_ALLOWED=NO and the CLI zips the
    # .app of the archive as Payload/ into an .ipa (tauri-cli 2.11, --no-sign).
    "$TAURI_CLI" ios build --target aarch64 --no-sign "$@"
    ipa="$(find "$GEN_APPLE/build" -type f -name "*.ipa" -print -quit)"
    [ -n "$ipa" ] || { echo ">> no .ipa under $GEN_APPLE/build"; find "$GEN_APPLE/build" -maxdepth 3 | head -n 40; exit 1; }
    cp "$ipa" "$OUT/${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64-unsigned.ipa"
    echo ">> unsigned ipa: $OUT/${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64-unsigned.ipa"
    ;;
  device-inspect)
    # A release build, so the app runs as people get it, with the inspector of
    # WKWebView open (isInspectable) and the demo data of the products
    # (Settings, "Load demo data"; crates/shell/src/demo.rs): never a build
    # for anyone but us.
    "$TAURI_CLI" ios build --target aarch64 --no-sign --features devtools,demo "$@"
    ipa="$(find "$GEN_APPLE/build" -type f -name "*.ipa" -print -quit)"
    [ -n "$ipa" ] || { echo ">> no .ipa under $GEN_APPLE/build"; find "$GEN_APPLE/build" -maxdepth 3 | head -n 40; exit 1; }
    cp "$ipa" "$OUT/${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64-inspect-unsigned.ipa"
    echo ">> unsigned ipa with the inspector: $OUT/${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64-inspect-unsigned.ipa"
    ;;
  device-signed)
    : "${APPLE_DEVELOPMENT_TEAM:?APPLE_DEVELOPMENT_TEAM (the Team ID) is required for a signed build}"
    if [ -z "${APPLE_API_KEY:-}" ] && [ -z "${IOS_CERTIFICATE:-}" ]; then
      echo ">> a signed build needs APPLE_API_ISSUER, APPLE_API_KEY and APPLE_API_KEY_PATH (automatic signing) or IOS_CERTIFICATE, IOS_CERTIFICATE_PASSWORD and IOS_MOBILE_PROVISION (13.6)"
      exit 1
    fi
    # The share extension (<identifier>.share, Space and Chat) is a target of
    # its own, and the tauri CLI writes the team into the app's target alone:
    # without one the extension reached TestFlight signed without its
    # entitlements — no app group, «no app group» on the phone (the rc of
    # Space and Chat, 2026-11-30). It gets the team here, as
    # scripts/ios/device-env.sh gives it for a build on the phone; a team
    # line already in front of it is replaced, so a second run adds none.
    for pbx in "$GEN_APPLE"/*.xcodeproj/project.pbxproj; do
      IOS_SHARE_ID="$PRODUCT_IOS_IDENTIFIER.share" IOS_TEAM="$APPLE_DEVELOPMENT_TEAM" perl -0pi -e \
        's{^([ \t]*)(?:DEVELOPMENT_TEAM = [^;\n]*;\n[ \t]*)?PRODUCT_BUNDLE_IDENTIFIER = \Q$ENV{IOS_SHARE_ID}\E;}{${1}DEVELOPMENT_TEAM = $ENV{IOS_TEAM};\n${1}PRODUCT_BUNDLE_IDENTIFIER = $ENV{IOS_SHARE_ID};}mg' "$pbx"
    done
    # The build archives and signs, then exports through Apple. When the
    # export alone fails on a lost network (scripts/ios/apple-net.sh), it is
    # done again from the archive just made — the build is not — at most
    # NET_TRIES times in all; any other failure stops here, as before.
    source "$IOS_SCRIPTS_DIR/apple-net.sh"
    build_log="$(mktemp)"
    started="$(mktemp)"
    status=0
    "$TAURI_CLI" ios build --target aarch64 --export-method "${EXPORT_METHOD:-release-testing}" "$@" 2>&1 | tee "$build_log" || status=$?
    if [ "$status" -ne 0 ]; then
      archive="$(find "$GEN_APPLE/build" -maxdepth 1 -type d -name "*.xcarchive" -newer "$started" -print -quit)"
      if [ -z "$archive" ] || ! apple_net_failure "$build_log"; then
        rm -f "$build_log" "$started"
        exit "$status"
      fi
      if [ -z "${APPLE_API_KEY_PATH:-}" ] || [ -z "${APPLE_API_KEY:-}" ] || [ -z "${APPLE_API_ISSUER:-}" ]; then
        echo ">> the export failed on a lost network, and it is tried again only with the key of App Store Connect (APPLE_API_KEY_PATH, APPLE_API_KEY, APPLE_API_ISSUER)"
        rm -f "$build_log" "$started"
        exit "$status"
      fi
      # The options tauri wrote are gone with its run: the same ones again,
      # and the build number of the archive kept as it is.
      options="$(mktemp).plist"
      cat > "$options" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>${EXPORT_METHOD:-release-testing}</string>
  <key>teamID</key><string>${APPLE_DEVELOPMENT_TEAM}</string>
  <key>signingStyle</key><string>automatic</string>
  <key>destination</key><string>export</string>
  <key>manageAppVersionAndBuildNumber</key><false/>
</dict>
</plist>
PLIST
      export_dir="$GEN_APPLE/build/export-again"
      pause="$NET_PAUSE"
      try=2
      while :; do
        echo ">> the export failed on a lost network: again from $(basename "$archive") in ${pause}s (try $try of $NET_TRIES)"
        sleep "$pause"
        rm -rf "$export_dir"
        status=0
        xcodebuild -exportArchive -archivePath "$archive" -exportPath "$export_dir" -exportOptionsPlist "$options" \
          -allowProvisioningUpdates -authenticationKeyPath "$APPLE_API_KEY_PATH" \
          -authenticationKeyID "$APPLE_API_KEY" -authenticationKeyIssuerID "$APPLE_API_ISSUER" \
          2>&1 | tee "$build_log" || status=$?
        [ "$status" -eq 0 ] && break
        if [ "$try" -ge "$NET_TRIES" ] || ! apple_net_failure "$build_log"; then
          rm -f "$build_log" "$started" "$options"
          exit "$status"
        fi
        try=$((try + 1))
        pause=$((pause * 2))
      done
      rm -f "$options"
      ipa_dir="$export_dir"
    else
      ipa_dir="$GEN_APPLE/build"
    fi
    rm -f "$build_log" "$started"
    ipa="$(find "$ipa_dir" -type f -name "*.ipa" -print -quit)"
    [ -n "$ipa" ] || { echo ">> no .ipa under $ipa_dir"; find "$GEN_APPLE/build" -maxdepth 3 | head -n 40; exit 1; }
    bash "$IOS_SCRIPTS_DIR/check-ipa.sh" "$ipa"
    cp "$ipa" "$OUT/${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64.ipa"
    echo ">> signed ipa: $OUT/${ASSET_NAME}_${PRODUCT_VERSION}_ios-arm64.ipa"
    ;;
esac
du -sh "$OUT"/* 2>/dev/null || true
