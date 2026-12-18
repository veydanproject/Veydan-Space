// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import {
  addItem,
  canRedo,
  canUndo,
  clearItems,
  commit,
  CROP_MIN,
  cropTo,
  HISTORY_MAX,
  isEmpty,
  MAX_STROKE_POINTS,
  newDoc,
  nextId,
  outSize,
  raiseItem,
  redo,
  removeItem,
  replaceItem,
  resetFrame,
  start,
  thinned,
  turnBy,
  undo,
} from './model';
import type { Doc, Stroke, TextItem } from './types';

const stroke = (id: number): Stroke => ({ kind: 'stroke', id, ink: 'pen', color: '#f00', width: 4, points: [{ x: 1, y: 1 }] });
const text = (id: number): TextItem => ({
  kind: 'text', id, text: 'hi', color: '#fff', style: 'plain', at: { x: 10, y: 10 }, size: 20, scale: 1, angle: 0,
});
const doc = newDoc({ w: 800, h: 600 });

describe('a new document', () => {
  it('is the whole picture, not turned, with nothing drawn', () => {
    expect(doc).toEqual({ source: { w: 800, h: 600 }, crop: { x: 0, y: 0, w: 800, h: 600 }, turn: 0, items: [] });
    expect(isEmpty(doc)).toBe(true);
  });
});

describe('the history', () => {
  it('goes back and forth through the steps', () => {
    const a = addItem(doc, stroke(1));
    const b = addItem(a, stroke(2));
    let h = commit(commit(start(doc), a), b);
    expect(canUndo(h)).toBe(true);
    expect(canRedo(h)).toBe(false);
    h = undo(undo(h));
    expect(h.now).toBe(doc);
    expect(canRedo(h)).toBe(true);
    h = redo(h);
    expect(h.now).toBe(a);
  });

  it('does nothing at the first step or with nothing undone', () => {
    const h = start(doc);
    expect(undo(h)).toBe(h);
    expect(redo(h)).toBe(h);
  });

  it('takes the same document again as no step', () => {
    const h = start(doc);
    expect(commit(h, doc)).toBe(h);
  });

  it('forgets what was undone once a new step is made', () => {
    const a = addItem(doc, stroke(1));
    const h = commit(undo(commit(start(doc), a)), addItem(doc, stroke(2)));
    expect(h.future).toEqual([]);
    expect(canRedo(h)).toBe(false);
  });

  it('keeps no more than the last steps', () => {
    let h = start(doc);
    const docs: Doc[] = [doc];
    for (let i = 1; i <= HISTORY_MAX + 20; i++) {
      const d = addItem(h.now, stroke(i));
      docs.push(d);
      h = commit(h, d);
    }
    expect(h.past.length).toBe(HISTORY_MAX);
    expect(h.past[0]).toBe(docs[20]);
    for (let i = 0; i < HISTORY_MAX + 5; i++) h = undo(h);
    expect(h.now).toBe(docs[20]);
  });
});

describe('the items', () => {
  it('gives ids above every one in the document, also after a removal', () => {
    expect(nextId(doc)).toBe(1);
    const d = addItem(addItem(addItem(doc, stroke(1)), stroke(5)), text(3));
    expect(nextId(d)).toBe(6);
    expect(nextId(removeItem(d, 3))).toBe(6);
    expect(nextId(removeItem(d, 1))).toBe(6);
  });

  it('shares what did not change', () => {
    const s = stroke(1);
    const d = addItem(addItem(doc, s), text(2));
    const r = replaceItem(d, { ...text(2), text: 'new' });
    expect(r.items[0]).toBe(s);
    expect(r.items[1]).toMatchObject({ text: 'new' });
    expect(d.items[1]).toMatchObject({ text: 'hi' });
  });

  it('leaves the document as it is for an unknown id', () => {
    const d = addItem(doc, stroke(1));
    expect(replaceItem(d, stroke(9))).toBe(d);
    expect(removeItem(d, 9)).toBe(d);
    expect(raiseItem(d, 9)).toBe(d);
    expect(replaceItem(d, d.items[0])).toBe(d);
  });

  it('brings a touched item to the front', () => {
    const d = addItem(addItem(addItem(doc, text(1)), stroke(2)), text(3));
    expect(raiseItem(d, 1).items.map((i) => i.id)).toEqual([2, 3, 1]);
    expect(raiseItem(d, 3)).toBe(d);
  });

  it('clears the drawing and keeps the frame', () => {
    const d = turnBy(cropTo(addItem(doc, stroke(1)), { x: 10, y: 10, w: 100, h: 100 }), 1);
    const c = clearItems(d);
    expect(c.items).toEqual([]);
    expect(c.crop).toBe(d.crop);
    expect(c.turn).toBe(90);
    expect(clearItems(c)).toBe(c);
    expect(clearItems(doc)).toBe(doc);
  });
});

describe('the crop', () => {
  it('is kept in whole pixels', () => {
    expect(cropTo(doc, { x: 10.4, y: 20.6, w: 100.2, h: 50 }).crop).toEqual({ x: 10, y: 21, w: 101, h: 50 });
  });

  it('is cut to the source', () => {
    expect(cropTo(doc, { x: -50, y: 500, w: 200, h: 400 }).crop).toEqual({ x: 0, y: 500, w: 150, h: 100 });
  });

  it('never gets a side shorter than the least', () => {
    expect(cropTo(doc, { x: 100, y: 100, w: 3, h: 0 }).crop).toEqual({ x: 100, y: 100, w: CROP_MIN, h: CROP_MIN });
    // Against the right and bottom edges it grows back into the picture.
    expect(cropTo(doc, { x: 790, y: 595, w: 5, h: 5 }).crop).toEqual({ x: 800 - CROP_MIN, y: 600 - CROP_MIN, w: CROP_MIN, h: CROP_MIN });
    // Wholly outside: the strip along the nearest edge.
    expect(cropTo(doc, { x: 900, y: -100, w: 50, h: 50 }).crop).toEqual({ x: 800 - CROP_MIN, y: 0, w: CROP_MIN, h: CROP_MIN });
  });

  it('takes a source smaller than the least side whole', () => {
    const small = newDoc({ w: 20, h: 10 });
    expect(cropTo(small, { x: 5, y: 5, w: 2, h: 2 }).crop).toEqual({ x: 0, y: 0, w: 20, h: 10 });
  });

  it('turns a rectangle drawn backwards the right way', () => {
    expect(cropTo(doc, { x: 300, y: 300, w: -100, h: -50 }).crop).toEqual({ x: 200, y: 250, w: 100, h: 50 });
  });

  it('gives the same document for the same crop', () => {
    expect(cropTo(doc, { x: 0, y: 0, w: 800, h: 600 })).toBe(doc);
  });
});

describe('the turn', () => {
  it('comes back after four quarters either way', () => {
    let d = doc;
    for (let i = 0; i < 4; i++) d = turnBy(d, 1);
    expect(d.turn).toBe(0);
    expect(turnBy(doc, -1).turn).toBe(270);
    expect(turnBy(turnBy(doc, -1), 1).turn).toBe(0);
  });

  it('swaps the sides of what leaves at 90 and 270', () => {
    const c = cropTo(doc, { x: 0, y: 0, w: 300, h: 100 });
    expect(outSize(c)).toEqual({ w: 300, h: 100 });
    expect(outSize(turnBy(c, 1))).toEqual({ w: 100, h: 300 });
    expect(outSize(turnBy(turnBy(c, 1), 1))).toEqual({ w: 300, h: 100 });
    expect(outSize(turnBy(c, -1))).toEqual({ w: 100, h: 300 });
  });

  it('is undone with the crop by a reset, the drawing kept', () => {
    const d = turnBy(cropTo(addItem(doc, stroke(1)), { x: 10, y: 10, w: 100, h: 100 }), 1);
    const r = resetFrame(d);
    expect(r.crop).toEqual(doc.crop);
    expect(r.turn).toBe(0);
    expect(r.items).toBe(d.items);
    expect(resetFrame(r)).toBe(r);
    expect(resetFrame(doc)).toBe(doc);
  });
});

describe('a document with something done', () => {
  it('is not empty', () => {
    expect(isEmpty(addItem(doc, stroke(1)))).toBe(false);
    expect(isEmpty(turnBy(doc, 1))).toBe(false);
    expect(isEmpty(cropTo(doc, { x: 1, y: 0, w: 799, h: 600 }))).toBe(false);
    expect(isEmpty(clearItems(addItem(doc, stroke(1))))).toBe(true);
  });
});

describe('a stroke made light', () => {
  const line = (n: number, gap: number) => Array.from({ length: n }, (_, i) => ({ x: i * gap, y: 0 }));

  it('drops points too near the last one kept, never the first nor the last', () => {
    const pts = [{ x: 0, y: 0 }, { x: 1, y: 0 }, { x: 2, y: 0 }, { x: 5, y: 0 }, { x: 6, y: 0 }];
    expect(thinned(pts, 3)).toEqual([{ x: 0, y: 0 }, { x: 5, y: 0 }, { x: 6, y: 0 }]);
    expect(thinned([{ x: 0, y: 0 }, { x: 0, y: 0 }, { x: 0, y: 0 }], 3)).toEqual([{ x: 0, y: 0 }, { x: 0, y: 0 }]);
  });

  it('gives the same list when nothing is dropped, and is steady when done again', () => {
    const pts = line(10, 5);
    expect(thinned(pts, 2)).toBe(pts);
    const once = thinned(line(100, 1), 3.5);
    expect(thinned(once, 3.5)).toBe(once);
    expect(thinned([], 3)).toEqual([]);
    expect(thinned([{ x: 1, y: 1 }], 3)).toEqual([{ x: 1, y: 1 }]);
  });

  it('keeps no more than the most points, the ends among them', () => {
    for (const n of [MAX_STROKE_POINTS + 1, 2 * MAX_STROKE_POINTS, 3 * MAX_STROKE_POINTS + 7]) {
      const pts = line(n, 1);
      const t = thinned(pts, 0);
      expect(t.length).toBeLessThanOrEqual(MAX_STROKE_POINTS);
      expect(t.length).toBeGreaterThan(MAX_STROKE_POINTS / 2);
      expect(t[0]).toBe(pts[0]);
      expect(t[t.length - 1]).toBe(pts[n - 1]);
    }
    const fits = line(MAX_STROKE_POINTS, 1);
    expect(thinned(fits, 0)).toBe(fits);
  });
});
