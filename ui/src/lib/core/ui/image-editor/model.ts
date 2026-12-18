// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The document of the picture editor and its steps back and forth. A change
// never touches a document: it gives a new one that shares every item it did
// not change, so a step of the history costs a list, not a copy of the
// drawing, and "nothing changed" is the same object coming back.

import { keptInside } from './geometry';
import type { Doc, History, Item, Rect, Size, StrokePoint, Turn } from './types';

/** How many steps back are kept; the oldest are forgotten past it. */
export const HISTORY_MAX = 100;
/** The least side of the kept part, in source pixels (less only when the source itself is smaller). */
export const CROP_MIN = 32;
/** The most points a stroke keeps; a longer scribble keeps every n-th of them. */
export const MAX_STROKE_POINTS = 4000;

/** A document of `source` with nothing done: the whole picture, not turned, nothing drawn. */
export function newDoc(source: Size): Doc {
  return { source, crop: { x: 0, y: 0, w: source.w, h: source.h }, turn: 0, items: [] };
}

// ── History ──────────────────────────────────────────────────────────────────

/** A history that starts at `doc`. */
export function start(doc: Doc): History {
  return { past: [], now: doc, future: [] };
}

/** A new step: `doc` is shown, what was undone is gone. The same document again is no step. */
export function commit(h: History, doc: Doc): History {
  if (doc === h.now) return h;
  const past = [...h.past, h.now];
  if (past.length > HISTORY_MAX) past.splice(0, past.length - HISTORY_MAX);
  return { past, now: doc, future: [] };
}

/** One step back; at the first step the history itself. */
export function undo(h: History): History {
  if (h.past.length === 0) return h;
  return { past: h.past.slice(0, -1), now: h.past[h.past.length - 1], future: [h.now, ...h.future] };
}

/** One step forward again; with nothing undone the history itself. */
export function redo(h: History): History {
  if (h.future.length === 0) return h;
  return { past: [...h.past, h.now], now: h.future[0], future: h.future.slice(1) };
}

export const canUndo = (h: History): boolean => h.past.length > 0;
export const canRedo = (h: History): boolean => h.future.length > 0;

// ── Items ────────────────────────────────────────────────────────────────────

/** An id for a new item: larger than every id in the document, 1 in an empty one. */
export function nextId(doc: Doc): number {
  let max = 0;
  for (const it of doc.items) if (it.id > max) max = it.id;
  return max + 1;
}

/** The document with `item` laid over everything made before it. */
export function addItem(doc: Doc, item: Item): Doc {
  return { ...doc, items: [...doc.items, item] };
}

/** The document with the item of `item.id` replaced in its place; an unknown id, or the very same item, leaves it as it is. */
export function replaceItem(doc: Doc, item: Item): Doc {
  const i = doc.items.findIndex((it) => it.id === item.id);
  if (i < 0 || doc.items[i] === item) return doc;
  const items = doc.items.slice();
  items[i] = item;
  return { ...doc, items };
}

/** The document without the item of `id`; an unknown id leaves it as it is. */
export function removeItem(doc: Doc, id: number): Doc {
  const i = doc.items.findIndex((it) => it.id === id);
  if (i < 0) return doc;
  return { ...doc, items: [...doc.items.slice(0, i), ...doc.items.slice(i + 1)] };
}

/** The item of `id` moved to the end, over the others: a text that is touched comes to the front. */
export function raiseItem(doc: Doc, id: number): Doc {
  const i = doc.items.findIndex((it) => it.id === id);
  if (i < 0 || i === doc.items.length - 1) return doc;
  return { ...doc, items: [...doc.items.slice(0, i), ...doc.items.slice(i + 1), doc.items[i]] };
}

/** «Очистить всё»: nothing drawn, the crop and the turn kept. */
export function clearItems(doc: Doc): Doc {
  return doc.items.length === 0 ? doc : { ...doc, items: [] };
}

// ── Frame ────────────────────────────────────────────────────────────────────

const sameRect = (a: Rect, b: Rect) => a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;

/** The part kept: `rect` in whole pixels, inside the source, no side shorter than `CROP_MIN` (or the source's side). */
export function cropTo(doc: Doc, rect: Rect): Doc {
  const l = Math.round(rect.x);
  const t = Math.round(rect.y);
  const whole = { x: l, y: t, w: Math.round(rect.x + rect.w) - l, h: Math.round(rect.y + rect.h) - t };
  const crop = keptInside(whole, doc.source, CROP_MIN);
  return sameRect(crop, doc.crop) ? doc : { ...doc, crop };
}

/** A quarter turn clockwise (1) or back (-1). */
export function turnBy(doc: Doc, dir: 1 | -1): Doc {
  return { ...doc, turn: ((doc.turn + 90 * dir + 360) % 360) as Turn };
}

/** The whole picture again, not turned; the drawing stays. */
export function resetFrame(doc: Doc): Doc {
  const whole = { x: 0, y: 0, w: doc.source.w, h: doc.source.h };
  if (doc.turn === 0 && sameRect(doc.crop, whole)) return doc;
  return { ...doc, crop: whole, turn: 0 };
}

/** The size of the picture as it leaves: the crop's, its sides swapped by a quarter turn. */
export function outSize(doc: Doc): Size {
  const { w, h } = doc.crop;
  return doc.turn === 90 || doc.turn === 270 ? { w: h, h: w } : { w, h };
}

/** Nothing was done: nothing drawn, the whole picture, not turned. */
export function isEmpty(doc: Doc): boolean {
  const { crop, source } = doc;
  return doc.items.length === 0 && doc.turn === 0 && crop.x === 0 && crop.y === 0 && crop.w === source.w && crop.h === source.h;
}

// ── Strokes ──────────────────────────────────────────────────────────────────

/**
 * The points of a stroke made light: a point nearer than `minDist` to the
 * last one kept is dropped (the first and the last always stay), and a stroke
 * still longer than `MAX_STROKE_POINTS` keeps every n-th point. Points that
 * lose nothing come back as the same list.
 */
export function thinned(points: StrokePoint[], minDist: number): StrokePoint[] {
  const n = points.length;
  if (n <= 2) return points;
  let kept: StrokePoint[] = [points[0]];
  let last = points[0];
  for (let i = 1; i < n - 1; i++) {
    const p = points[i];
    if (Math.hypot(p.x - last.x, p.y - last.y) >= minDist) {
      kept.push(p);
      last = p;
    }
  }
  kept.push(points[n - 1]);
  if (kept.length > MAX_STROKE_POINTS) {
    const all = kept;
    const step = Math.ceil((all.length - 1) / (MAX_STROKE_POINTS - 1));
    kept = [];
    for (let i = 0; i < all.length - 1; i += step) kept.push(all[i]);
    kept.push(all[all.length - 1]);
  }
  return kept.length === n ? points : kept;
}
