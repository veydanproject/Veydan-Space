// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The level a photo is sent at, chosen for one sending (the owner,
// 2026-12-19): SD by default, made smaller (1280 on its longer side), HD
// sharper and larger (2560), Full the file as it is. The same names as
// the messenger's (`messenger_media::prepare::PhotoQuality`). A video takes
// the same level where this device compresses videos (videoPlan.ts); a GIF
// and any other file go as they are whatever is chosen.

/** `sd` (the default) | `hd` | `full`. */
export type PhotoQuality = 'sd' | 'hd' | 'full';

/** In the order the control shows them. */
export const PHOTO_QUALITIES: readonly PhotoQuality[] = ['sd', 'hd', 'full'];

/** What every new sending starts with. */
export const DEFAULT_PHOTO_QUALITY: PhotoQuality = 'sd';

/**
 * A file the level applies to, by its name: a still photo the messenger
 * makes smaller (JPEG, PNG, WebP; a phone's HEIC becomes a JPEG when it is
 * picked). A GIF, an SVG, a video go as they are. Whether a PNG can be seen
 * through (and so goes as it is) its name does not tell: it counts.
 */
export function qualityApplies(name: string): boolean {
  return /\.(jpe?g|png|webp|heic|heif)$/i.test(name);
}

/**
 * The level a picked file goes at: one the sheet's «Файл» gave (`asFile`)
 * goes as it is, whatever was chosen; any other at the level of its sending.
 */
export function levelOf(file: { asFile?: boolean }, level: PhotoQuality): PhotoQuality {
  return file.asFile ? 'full' : level;
}
