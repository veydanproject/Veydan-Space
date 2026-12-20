// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// «Save as» of the viewer: the file of what it shows goes where the user
// picks, written by whoever opened it — a chat's message by the messenger
// (`messenger_media_save_as`), a channel's post by the channels
// (`ViewerItem.save`). A failure is told, never swallowed: the system's
// dialog may already have made the file at the place picked (Android makes
// an empty one), and the user must know nothing was written into it.

import { messengerApi } from '../api';
import type { SaveAsOptions } from '$lib/core/ui/saveAs';
import type { ViewerItem } from './viewer.svelte';

/** Asks where and has `write` write there (`$lib/core/ui/saveAs`); false when the user gave up. */
export type SavePlace = (options: SaveAsOptions, write: (dest: string) => Promise<void>) => Promise<boolean>;

/** What writes the file of an item to `dest`: its own saver, else the messenger's for its message. */
export function saverOf(it: ViewerItem): (dest: string) => Promise<unknown> {
  return it.save ?? ((dest) => messengerApi.media.saveAs(it.messageId, dest));
}

/** Saves the file of `it` where the user picks; a failure goes to `fail` (its text is the caller's), and false. */
export async function saveViewed(it: ViewerItem, place: SavePlace, options: SaveAsOptions, fail: (e: unknown) => void): Promise<boolean> {
  const write = saverOf(it);
  try {
    return await place(options, async (dest) => { await write(dest); });
  } catch (e) {
    fail(e);
    return false;
  }
}
