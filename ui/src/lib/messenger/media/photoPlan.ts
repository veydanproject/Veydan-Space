// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What a picked photo becomes at the level of its sending (the owner,
// 2026-12-20: «сжимай при выборе и показывай точный размер»): the runtime
// makes the smaller file as soon as the photo is picked and answers its
// exact size (`messenger_photo_plan`; a channel asks `channel_photo_plan`).
// The strip of picked files tells it on the photo's tile, as it tells what
// a video becomes (videoPlan.ts), but without «≈»: the size is the size of
// the file that is sent.

import { qualityApplies, type PhotoQuality } from './photoQuality';
import type { PlanLabel } from './videoPlan';

/** The answer of `messenger_photo_plan`, as the runtime writes it. */
export interface PhotoPlan {
  /** The picture goes unchanged at this level (Full, a GIF, one already small, one seen through): its pixels, never its metadata. */
  as_is: boolean;
  /** The source's size, bytes; 0 when the runtime did not read the path. */
  size: number;
  /** The size of the file that is sent at this level, bytes: with `as_is`, `size` or a little under it (the metadata went). */
  expected: number;
  /** Width and height of what is sent, when known. */
  dim: [number, number] | null;
  /** The preview of the photo for its tile, a small JPEG as a `data:` url (the one its message carries), when it decodes. */
  thumb?: string | null;
}

const count = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null);

/** The answer read as a plan; `null` when it is not one (an older core, a broken answer): nothing is promised of the photo. */
export function asPhotoPlan(raw: unknown): PhotoPlan | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const size = count(r.size);
  const expected = count(r.expected);
  if (typeof r.as_is !== 'boolean' || size === null || expected === null) return null;
  const d = r.dim;
  const dim = Array.isArray(d) && d.length === 2 && count(d[0]) !== null && count(d[1]) !== null ? ([d[0], d[1]] as [number, number]) : null;
  const thumb = typeof r.thumb === 'string' && r.thumb.startsWith('data:image/') ? r.thumb : null;
  return { as_is: r.as_is, size, expected, dim, ...(thumb ? { thumb } : {}) };
}

/**
 * The level a picked photo is asked of, or `null` when it is not asked: a
 * file the level does not apply to by its name (a GIF, an SVG, a video),
 * one «Файл» gave, one that goes as a file (`note`), or Full: each goes as
 * it is, and its tile says its size alone.
 */
export function photoAskedAt(file: { name: string; asFile?: boolean; note?: unknown }, level: PhotoQuality): PhotoQuality | null {
  return level !== 'full' && photoMadeAhead(file) ? level : null;
}

/**
 * A picked file the runtime may be making smaller ahead, at whatever level:
 * a photo the level applies to, not one «Файл» gave nor one that goes as a
 * file. Taken out unsent, it is let go (`PhotoPlans.forget`).
 */
export function photoMadeAhead(file: { name: string; asFile?: boolean; note?: unknown }): boolean {
  return !file.asFile && !file.note && qualityApplies(file.name);
}

/**
 * The words of a picked photo at a level. While its plan is asked
 * (`undefined`): the size alone, the place of the second line kept. Made
 * smaller: the size and the exact size of what is sent («16 MB → 227 KB»).
 * It goes as it is, or its question failed (`null`): the size alone.
 * `size`: what the page knows of the file, when the answer tells none.
 */
export function photoLabel(plan: PhotoPlan | null | undefined, size: number, fmt: (bytes: number) => string): PlanLabel {
  const total = plan?.size || Math.max(0, size || 0);
  const from = total > 0 ? fmt(total) : '';
  const alone = (pending = false): PlanLabel => ({ size: from, to: '', line: from, uncompressed: false, pending });
  if (plan === undefined) return alone(true);
  if (plan === null || plan.as_is || !from || !(plan.expected > 0 && plan.expected < total)) return alone();
  const to = fmt(plan.expected);
  return { size: from, to, line: `${from} → ${to}`, uncompressed: false, pending: false };
}

/** A picked file as a tray holds it, for what is let go when it leaves. */
export interface PickedPhoto {
  path: string;
  name: string;
  kind?: string;
  asFile?: boolean;
  note?: unknown;
}

/**
 * A picked file the runtime reads ahead for its tile and its sending,
 * whatever way it goes: a picture by its name or its kind (one «Файл» gave
 * too: it goes without its metadata, and its tile shows its preview), not
 * one that goes as a file because nothing reads it (`note`).
 */
export function photoReadAhead(file: { name: string; kind?: string; note?: unknown }): boolean {
  return !file.note && (file.kind === 'image' || qualityApplies(file.name));
}

/**
 * The paths to let go when `gone` leave a tray unsent and `kept` stay in
 * it: pictures the runtime may have read ahead, each once, never one another
 * tile of the tray still holds (the same file picked twice).
 */
export function pathsToForget(gone: readonly PickedPhoto[], kept: readonly PickedPhoto[]): string[] {
  const held = new Set(kept.map((f) => f.path));
  const out = new Set<string>();
  for (const f of gone) if (f.path && photoReadAhead(f) && !held.has(f.path)) out.add(f.path);
  return [...out];
}
