// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// «В галерею» of the viewer on a phone: the photo or the video it shows goes
// into the phone's gallery (Android: Pictures/Veydan, a video Movies/Veydan;
// iOS: the photo library), put there by whoever opened it — a chat's message
// by the messenger (`messenger_media_save_gallery`), a channel's post by the
// channels (`ViewerItem.toGallery`). A picture goes without its metadata and
// under a name of now (saveName.ts), so it is the newest one there. A
// computer has no gallery: «Save as» is its way (saveViewed.ts).

import { mediaErrorCode, messengerApi, messengerError } from '../api';
import { mediaErrorKey, type MediaErrorKey } from './errors';
import { saveName } from './saveName';
import type { ViewerItem } from './viewer.svelte';

/** What the galleries of both phones keep, by the extension of a name; the core tells it again by the bytes. */
const TAKEN: Record<string, readonly string[]> = {
  image: ['jpg', 'jpeg', 'png', 'gif', 'webp', 'heic', 'heif'],
  video: ['mp4', 'm4v', 'mov'],
};

/** Whether «В галерею» is offered for a file of this name and kind: a photo or a video a gallery keeps. */
export function galleryTakes(name: string, kind: string): boolean {
  const dot = name.lastIndexOf('.');
  return dot > 0 && !!TAKEN[kind]?.includes(name.slice(dot + 1).toLowerCase());
}

/** What puts the file of an item into the gallery: its own, else the messenger's for its message. */
export function galleryOf(it: ViewerItem): (name: string) => Promise<unknown> {
  return it.toGallery ?? ((name) => messengerApi.media.toGallery(it.messageId, name));
}

export type GalleryErrorKey = 'msg_media_gallery_denied' | 'msg_media_gallery_failed' | MediaErrorKey;

/** The text of a failed saving: the user did not let the app add to the gallery, a code of the runtime, or that it failed. */
export function galleryErrorKey(e: unknown): GalleryErrorKey {
  if (messengerError(e).includes('storage_denied')) return 'msg_media_gallery_denied';
  const code = mediaErrorCode(e);
  return code ? mediaErrorKey(code) : 'msg_media_gallery_failed';
}

/** Puts the file of `it` into the gallery under a name of `now`; a failure goes to `fail`, and false. */
export async function saveToGallery(it: ViewerItem, fail: (key: GalleryErrorKey) => void, now: Date = new Date()): Promise<boolean> {
  try {
    await galleryOf(it)(saveName(it.name, it.kind, now));
    return true;
  } catch (e) {
    fail(galleryErrorKey(e));
    return false;
  }
}
