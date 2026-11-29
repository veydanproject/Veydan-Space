// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Which recording is sounding now. Players watch it and pause themselves
// when another one starts.

class Playback {
  current = $state<string | null>(null);
}

export const playback = new Playback();
