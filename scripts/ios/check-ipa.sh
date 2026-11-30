#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
#
# A signed .ipa before it goes to App Store Connect (scripts/ios/build.sh
# device-signed, internal/platform-spec.md 13.6):
#   scripts/ios/check-ipa.sh <file.ipa>
# Every bundle of it — the app and each extension of PlugIns/ — whose
# provisioning profile grants app groups must carry them in its own
# signature: a bundle signed without them cannot open the container of the
# group, and the share extension then says «no app group» (the rc of Space
# and Chat, 2026-11-30: the tauri CLI archived the extension unsigned, and
# the export gave its signature no entitlements). Prints what each bundle carries; fails on the first that
# lacks a group its profile grants. macOS only (codesign, security, plutil).
set -euo pipefail
IPA="${1:?usage: check-ipa.sh <file.ipa>}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
unzip -q "$IPA" -d "$work"

# The app groups of a plist, one per line (none: nothing).
groups() {
  { /usr/libexec/PlistBuddy -c 'Print :com.apple.security.application-groups' "$1" 2>/dev/null || true; } \
    | sed -n 's/^ *\(group\.[^ ]*\)$/\1/p' | sort
}

bad=0
while IFS= read -r -d '' bundle; do
  name="${bundle#"$work/Payload/"}"
  profile="$bundle/embedded.mobileprovision"
  if [ ! -f "$profile" ]; then
    echo ">> check-ipa: $name has no provisioning profile"
    bad=1
    continue
  fi
  security cms -D -i "$profile" > "$work/profile.plist" 2>/dev/null
  plutil -extract Entitlements xml1 -o "$work/granted.plist" "$work/profile.plist"
  codesign -d --entitlements - --xml "$bundle" > "$work/signed.plist" 2>/dev/null || true
  granted="$(groups "$work/granted.plist")"
  signed="$(groups "$work/signed.plist")"
  echo ">> check-ipa: $name — groups granted: ${granted:-none}; signed: ${signed:-none}"
  if [ -n "$granted" ] && [ -z "$signed" ]; then
    echo ">> check-ipa: $name is signed without the app groups its profile grants (${granted//$'\n'/, }): it could not open their container"
    bad=1
  fi
done < <(find "$work/Payload" \( -name '*.app' -o -name '*.appex' \) -type d -print0)
[ "$bad" -eq 0 ] || exit 1
echo ">> check-ipa: $(basename "$IPA") ok"
