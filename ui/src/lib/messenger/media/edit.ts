// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Drawing on a picture of a chat: which pictures the editor takes, how a message's
// picture reaches it, and how its result goes back into the tray. The editor itself
// is a service of the core (`imageEditor`); a composer imports what it gives back
// in its own way, so nothing here knows a composer.

import { imageEditor } from '$lib/core/ui/image-editor/editor.svelte';
import type { EditedImage, EditSource } from '$lib/core/ui/image-editor/types';
import { messengerApi } from '../api';

/** The still pictures the editor takes, by type. GIF would lose its motion, SVG is no picture of pixels, HEIC no webview reads. */
const MIMES = new Set(['image/jpeg', 'image/png', 'image/webp', 'image/bmp', 'image/avif']);
const EXTENSIONS = new Set(['jpg', 'jpeg', 'png', 'webp', 'bmp', 'avif']);

/** A still picture the editor takes: by its type when it is known, else by the extension of its name. */
export function editable(name: string, mime?: string | null): boolean {
  const type = mime?.split(';')[0].trim().toLowerCase();
  if (type) return MIMES.has(type);
  const dot = name.lastIndexOf('.');
  return dot >= 0 && EXTENSIONS.has(name.slice(dot + 1).trim().toLowerCase());
}

/** The viewer's brush: offered when the screen can take the result, the item is an editable picture and it is really shown. */
export function canEditViewed(item: { kind: string; name: string } | null, offered: boolean, blind = false): boolean {
  return offered && !blind && item?.kind === 'image' && editable(item.name);
}

/** Opens the editor on `source`; the caller imports what comes back. `null`: the user left. */
export function editPicture(source: EditSource): Promise<EditedImage | null> {
  return imageEditor.open(source);
}

/** The picture of a message as the editor takes it; `null` when it is not on this device or not a picture. A failure is the api's. */
export async function messageSource(messageId: string, name: string): Promise<EditSource | null> {
  const src = await messengerApi.media.dataUrl(messageId);
  return src ? { src, name } : null;
}

/** The tray with the entry `key` made `next` in its place; the same list when that entry is gone (the user removed it meanwhile). */
export function replaceByKey<T extends { key: number }>(list: T[], key: number, next: Omit<T, 'key'>): T[] {
  if (!list.some((x) => x.key === key)) return list;
  return list.map((x) => (x.key === key ? ({ ...next, key } as T) : x));
}
