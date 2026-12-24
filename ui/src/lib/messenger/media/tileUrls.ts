// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The addresses the pictures of conversations were shown from, kept while
// the app runs: a picture drawn again (its chat opened once more, its
// message drawn anew) stands at once, without asking the core where it is.
// An address that stopped answering is dropped by the one that tried it.

/** What a picture is shown from: `src` in the conversation, `full` in the viewer (the file itself). */
export interface KeptUrl { src: string; full: string | null }

/** The most addresses kept: under what the app's server keeps names for (media_server.rs, two a picture). */
export const KEPT_URLS = 1200;

const kept = new Map<string, KeptUrl>();

/** The key of a message's picture: a tile of an album has a smaller copy than a picture alone. */
export const urlKey = (messageId: string, small: boolean) => `${messageId}|${small ? 's' : 'l'}`;

export const tileUrls = {
  /** The address kept under `key`; asked for, it is the newest. */
  get(key: string): KeptUrl | null {
    const v = kept.get(key);
    if (!v) return null;
    kept.delete(key);
    kept.set(key, v);
    return v;
  },
  /** Keeps `v` under `key`; past the bound the one asked for longest ago goes. */
  set(key: string, v: KeptUrl) {
    kept.delete(key);
    kept.set(key, v);
    while (kept.size > KEPT_URLS) {
      const oldest = kept.keys().next();
      if (oldest.done) break;
      kept.delete(oldest.value);
    }
  },
  drop(key: string) { kept.delete(key); },
  /** Another account, or none: nothing of the one that was. */
  clear() { kept.clear(); },
  get size() { return kept.size; },
};
