#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Veydan Project
# SPDX-License-Identifier: AGPL-3.0-only
# Additional terms of the licence (its section 7): NOTICE.md
#
# A failure of the network on the way to Apple, told apart from every other
# failure. The export of a signed iOS build and the upload to App Store
# Connect talk to Apple; a runner of GitHub that loses its network for a
# moment fails them with words like "The network connection was lost", and
# then also "No profiles for … were found" and "No signing certificate …
# found", which are only what the lost network left behind. Such a failure
# is tried again; any other one (a profile that truly is missing, a build
# number already taken, a broken archive) fails at once, as before.
#
#   source scripts/ios/apple-net.sh
#   apple_net_failure <log file>   # 0: the log shows a lost network, 1: it does not

# What Apple's tools print when the network went away (NSURLError -1001
# timed out, -1005 connection lost, -1009 offline, a failed DNS lookup).
APPLE_NET_PATTERNS=(
  'The network connection was lost'
  'The Internet connection appears to be offline'
  'The request timed out'
  'A server with the specified hostname could not be found'
  'Could not connect to the server'
  'NSURLErrorDomain Code=-100[159]'
  'NSURLErrorDomain error -100[159]'
)

apple_net_failure() {
  local log="$1" pattern
  [ -f "$log" ] || return 1
  for pattern in "${APPLE_NET_PATTERNS[@]}"; do
    grep -Eq -- "$pattern" "$log" && return 0
  done
  return 1
}

# How many times in all, and the pause before the next try (seconds): the
# pause doubles each time (60, 120).
NET_TRIES="${NET_TRIES:-3}"
NET_PAUSE="${NET_PAUSE:-60}"
