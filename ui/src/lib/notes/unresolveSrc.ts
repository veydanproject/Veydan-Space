// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The way back from a display URL of an attachment to the path the note text keeps. The model
// holds `attachments/<noteId>/<name>`; the editors resolve it for the screen (an `asset:` URL on a
// computer, a `blob:` URL on a phone), and the same resolved form reaches the clipboard and a drag,
// so a picture cut and pasted inside the editor must be mapped back before it is saved.

import { attachmentHref } from '$lib/notes/markdown';

/** A note id as a path segment: one plain segment, no separators or dots. */
const NOTE_ID = /^[A-Za-z0-9_-]{1,64}$/;

/** What `convertFileSrc` makes of a path: `asset://localhost/<enc>` (`http://asset.localhost/<enc>` on Windows and Android, https with the secure scheme). */
const ASSET_PREFIXES = ['asset://localhost/', 'http://asset.localhost/', 'https://asset.localhost/'];

export type UnresolveSrc = (src: string) => string;

/** The relative path of an attachment, names encoded as the editor writes a link. */
export function attachmentSrc(noteId: string, name: string): string {
  return attachmentHref(`attachments/${noteId}/${name}`);
}

/**
 * The attachment an `asset:` URL of this app points at: its path, decoded, ends with
 * `/attachments/<noteId>/<name>` (`\` separators too, as on Windows). Any note id of the right shape
 * is taken, not only the open note's. Else null.
 */
export function attachmentOfAssetUrl(url: string): { noteId: string; name: string } | null {
  const prefix = ASSET_PREFIXES.find((p) => url.toLowerCase().startsWith(p));
  if (!prefix) return null;
  let path: string;
  try {
    path = decodeURIComponent(url.slice(prefix.length).replace(/[?#].*$/, ''));
  } catch {
    return null;
  }
  const parts = path.replaceAll('\\', '/').split('/');
  const n = parts.length;
  if (n < 3 || parts[n - 3] !== 'attachments') return null;
  const [noteId, name] = [parts[n - 2], parts[n - 1]];
  if (!NOTE_ID.test(noteId) || !name || name === '.' || name === '..') return null;
  return { noteId, name };
}

/** A resolved `asset:` URL of an attachment back to its relative path; any other URL as it is. */
export const unresolveAssetSrc: UnresolveSrc = (src) => {
  const a = attachmentOfAssetUrl(src);
  return a ? attachmentSrc(a.noteId, a.name) : src;
};

/**
 * The phone's: a `blob:` URL found among the ones the page made (name -> URL) goes back to
 * `attachments/<noteId>/<name>` (`noteId` is read at the time: a new note gets its id at the first save). A `blob:` URL not in the table is left; it is not guessed.
 */
export function unresolveBlobSrc(noteId: () => string, urls: () => Record<string, string | undefined> | ReadonlyMap<string, string>): UnresolveSrc {
  return (src) => {
    if (!src.startsWith('blob:')) return src;
    const table = urls();
    const entries = table instanceof Map ? [...table.entries()] : Object.entries(table);
    const hit = entries.find(([, url]) => url === src);
    return hit ? attachmentSrc(noteId(), hit[0]) : src;
  };
}
