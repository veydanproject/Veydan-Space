// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The «Обрезка» tab without the screen: the whole picture as it is turned,
// the kept part's frame on it, which handle a finger takes, and where the
// frame goes for a finger's shift or a key. The maths of the frame in the
// source (dragCrop, turnedVector, turnedHandle) is geometry.ts's; this file
// only takes the screen there and back.

import { dragCrop, toOut, turnedHandle, turnedVector, type CropHandle, type Fit } from './geometry';
import { CROP_MIN } from './model';
import type { Doc, Point, Rect } from './types';

/** How far from a handle a finger still takes it, in CSS pixels. */
export const CROP_REACH = 22;
/** The air round the whole picture in the tab, so the handles at its edges are still in reach. */
export const CROP_PAD = 28;
/**
 * The same air under a finger. A phone with gesture navigation takes for its
 * own «назад» a touch that starts within some 30 px of the screen's side (seen
 * on Android: the stroke is cancelled, the editor closes), so the frame of the
 * whole picture has to stand clear of that strip with its handles.
 */
export const CROP_PAD_TOUCH = 44;
/** The least side of the frame on the screen, in CSS pixels: two corner marks and room between them. */
export const CROP_MIN_SCREEN = 56;

/** The least side of the frame in the source at `scale` stage pixels per source pixel: CROP_MIN, or more where that would show too small. */
export const cropLeast = (scale: number) => Math.max(CROP_MIN, CROP_MIN_SCREEN / scale);

/** The whole source, turned as the document is: what the tab shows, the paint and the texts on it. */
export function whole(doc: Doc): Doc {
  const { w, h } = doc.source;
  const c = doc.crop;
  return c.x === 0 && c.y === 0 && c.w === w && c.h === h ? doc : { ...doc, crop: { x: 0, y: 0, w, h } };
}

/** The kept part on the stage, the whole turned picture lying there at `f`. */
export function frameRect(doc: Doc, f: Fit): Rect {
  const all = whole(doc);
  const { x, y, w, h } = doc.crop;
  const a = toOut(all, { x, y });
  const b = toOut(all, { x: x + w, y: y + h });
  const l = Math.min(a.x, b.x);
  const t = Math.min(a.y, b.y);
  return { x: f.x + l * f.scale, y: f.y + t * f.scale, w: Math.abs(b.x - a.x) * f.scale, h: Math.abs(b.y - a.y) * f.scale };
}

/**
 * What a finger at `p` takes of the frame seen on the stage. A side within
 * `reach` of it, a corner where two sides are (the corner wins over either
 * side), the whole frame inside it, nothing farther out. Inside the frame a
 * side reaches in no deeper than a quarter of the frame, so the middle half
 * of even a tiny frame still moves it.
 */
export function handleAt(p: Point, frame: Rect, reach = CROP_REACH): CropHandle | null {
  const l = frame.x;
  const t = frame.y;
  const r = frame.x + frame.w;
  const b = frame.y + frame.h;
  if (p.x < l - reach || p.x > r + reach || p.y < t - reach || p.y > b + reach) return null;
  const inX = Math.min(reach, frame.w / 4);
  const inY = Math.min(reach, frame.h / 4);
  // How near each side is: its distance, within reach outside and within the quarter inside.
  const near = (d: number, inward: number) => (d < 0 ? -d <= reach : d <= inward) ? Math.abs(d) : Infinity;
  const w = near(p.x - l, inX);
  const e = near(r - p.x, inX);
  const n = near(p.y - t, inY);
  const s = near(b - p.y, inY);
  const ew = w === Infinity && e === Infinity ? '' : w <= e ? 'w' : 'e';
  const ns = n === Infinity && s === Infinity ? '' : n <= s ? 'n' : 's';
  if (ns || ew) return (ns + ew) as CropHandle;
  return 'move';
}

/**
 * The kept part after `seen` (a handle as it shows on the turned picture) went
 * `d` on the stage at `scale` stage pixels per source pixel, from the frame
 * `start` the finger took.
 */
export function cropDragged(doc: Doc, start: Rect, seen: CropHandle, d: Point, scale: number): Rect {
  const v = turnedVector({ x: d.x / scale, y: d.y / scale }, doc.turn, true);
  return dragCrop(start, turnedHandle(seen, doc.turn), v, doc.source, cropLeast(scale));
}

/** How far a key moves the frame or a side of it: a hundredth of the source's longer side. */
export const cropStep = (doc: Doc) => Math.max(1, Math.round(Math.max(doc.source.w, doc.source.h) / 100));

const ARROWS: Record<string, Point> = { ArrowLeft: { x: -1, y: 0 }, ArrowRight: { x: 1, y: 0 }, ArrowUp: { x: 0, y: -1 }, ArrowDown: { x: 0, y: 1 } };

/**
 * The kept part after an arrow key on the focused frame, the arrow as seen on
 * the screen: the whole frame moves, or with Shift its bottom-right corner as
 * seen, its sides kept at `least` at the least. Null for any other key.
 */
export function cropKeyed(doc: Doc, key: string, shift: boolean, least = CROP_MIN): Rect | null {
  const a = ARROWS[key];
  if (!a) return null;
  const k = cropStep(doc);
  const v = turnedVector({ x: a.x * k, y: a.y * k }, doc.turn, true);
  return dragCrop(doc.crop, shift ? turnedHandle('se', doc.turn) : 'move', v, doc.source, least);
}

/** A text's centre kept inside the kept part, so a text moved by a finger cannot be lost beyond the cut. */
export function keptAt(at: Point, crop: Rect): Point {
  return { x: Math.min(Math.max(at.x, crop.x), crop.x + crop.w), y: Math.min(Math.max(at.y, crop.y), crop.y + crop.h) };
}
