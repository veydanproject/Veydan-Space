// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { Gestures, YOUNG_MS, YOUNG_PX, type PointerIn } from './gestures';

const touch = (id: number, x: number, y: number, t = 0, button = 0): PointerIn => ({ id, kind: 'touch', button, x, y, t });
const mouse = (x: number, y: number, button = 0, t = 0): PointerIn => ({ id: 1, kind: 'mouse', button, x, y, t });
const types = (a: { type: string }[]) => a.map((x) => x.type);

describe('one finger', () => {
  it('draws a stroke from down to up', () => {
    const g = new Gestures();
    expect(g.pointerDown(touch(1, 10, 10))).toEqual([{ type: 'capture', id: 1 }, { type: 'stroke-start', at: { x: 10, y: 10 } }]);
    expect(g.drawing).toBe(true);
    expect(g.pointerMove(touch(1, 20, 10, 5, -1))).toEqual([{ type: 'stroke-move', points: [{ x: 20, y: 10 }] }]);
    expect(g.pointerUp(touch(1, 20, 10, 9))).toEqual([{ type: 'stroke-end' }]);
    expect(g.drawing).toBe(false);
    expect(types(g.pointerDown(touch(2, 0, 0, 50)))).toEqual(['capture', 'stroke-start']);
  });

  it('hands on every coalesced point of a move, and a stylus its pressure', () => {
    const g = new Gestures();
    g.pointerDown({ id: 3, kind: 'pen', button: 0, x: 0, y: 0, t: 0, p: 0.2 });
    const pts = [1, 2, 3].map((x) => ({ id: 3, kind: 'pen' as const, button: -1, x, y: 0, t: x, p: x / 10 }));
    expect(g.pointerMove(pts[2], pts)).toEqual([{ type: 'stroke-move', points: [{ x: 1, y: 0, p: 0.1 }, { x: 2, y: 0, p: 0.2 }, { x: 3, y: 0, p: 0.3 }] }]);
  });

  it('drops the stroke when the system takes the pointer', () => {
    const g = new Gestures();
    g.pointerDown(touch(1, 0, 0));
    expect(g.pointerCancel(touch(1, 0, 0))).toEqual([{ type: 'stroke-cancel' }]);
    expect(g.pointerMove(touch(1, 5, 5, 1, -1))).toEqual([]);
  });

  it('pays no heed to a move of a pointer that is not down', () => {
    expect(new Gestures().pointerMove(mouse(5, 5, -1))).toEqual([]);
  });
});

describe('a second finger', () => {
  it('takes a young stroke back and moves the view with the first', () => {
    const g = new Gestures();
    g.pointerDown(touch(1, 100, 100, 0));
    g.pointerMove(touch(1, 104, 100, 50, -1));
    expect(g.pointerDown(touch(2, 200, 100, YOUNG_MS - 1))).toEqual([{ type: 'stroke-cancel' }, { type: 'capture', id: 2 }, { type: 'view-start' }]);
    // The fingers part to twice the way and the middle goes 10 down.
    const v = g.pointerMove(touch(2, 304, 110, 260, -1));
    expect(v).toHaveLength(1);
    expect(v[0]).toMatchObject({ type: 'view', from: { x: 152, y: 100 } });
    const view = v[0] as { scale: number; to: { x: number; y: number } };
    expect(view.scale).toBeCloseTo(200.25 / 96, 2);
    expect(view.to).toEqual({ x: 204, y: 105 });
    expect(types(g.pointerMove(touch(1, 90, 100, 270, -1)))).toEqual(['view']);
  });

  it('lets a stroke under way go on, too old or too long to be a slip', () => {
    for (const [t, far] of [[YOUNG_MS + 1, 0], [50, YOUNG_PX + 1]]) {
      const g = new Gestures();
      g.pointerDown(touch(1, 0, 0, 0));
      g.pointerMove(touch(1, far, 0, 10, -1));
      expect(g.pointerDown(touch(2, 300, 300, t))).toEqual([]);
      expect(types(g.pointerMove(touch(1, 40, 0, t + 5, -1)))).toEqual(['stroke-move']);
      expect(g.pointerMove(touch(2, 310, 300, t + 5, -1))).toEqual([]);
      expect(g.pointerUp(touch(1, 40, 0, t + 9))).toEqual([{ type: 'stroke-end' }]);
      // The finger left down starts nothing until every finger is up.
      expect(g.pointerMove(touch(2, 320, 300, t + 20, -1))).toEqual([]);
      expect(g.pointerUp(touch(2, 320, 300, t + 30))).toEqual([]);
      expect(types(g.pointerDown(touch(3, 0, 0, t + 40)))).toEqual(['capture', 'stroke-start']);
    }
  });

  it('after a pinch, the finger left down does not draw', () => {
    for (const first of [1, 2]) {
      const g = new Gestures();
      g.pointerDown(touch(1, 0, 0, 0));
      g.pointerDown(touch(2, 50, 0, 10));
      expect(g.pointerUp(touch(first, 0, 0, 100))).toEqual([]);
      const other = first === 1 ? 2 : 1;
      expect(g.pointerMove(touch(other, 80, 80, 110, -1))).toEqual([]);
      expect(g.pointerDown(touch(7, 5, 5, 120))).toEqual([]);
      g.pointerUp(touch(7, 5, 5, 130));
      expect(g.drawing).toBe(false);
      g.pointerUp(touch(other, 80, 80, 140));
      expect(types(g.pointerDown(touch(8, 0, 0, 150)))).toEqual(['capture', 'stroke-start']);
    }
  });

  it('a hand resting while a stylus draws takes nothing back', () => {
    const g = new Gestures();
    g.pointerDown({ id: 9, kind: 'pen', button: 0, x: 0, y: 0, t: 0 });
    expect(g.pointerDown(touch(2, 300, 300, 10))).toEqual([]);
    expect(g.drawing).toBe(true);
  });
});

describe('the mouse and the keys', () => {
  it('drags the view with the middle button, or the left with Space held', () => {
    const g = new Gestures();
    expect(g.pointerDown(mouse(10, 10, 1))).toEqual([{ type: 'capture', id: 1 }, { type: 'view-start' }]);
    expect(g.pointerMove(mouse(30, 15, -1))).toEqual([{ type: 'view', scale: 1, from: { x: 10, y: 10 }, to: { x: 30, y: 15 } }]);
    expect(g.pointerUp(mouse(30, 15, 1))).toEqual([]);
    g.space = true;
    expect(types(g.pointerDown(mouse(0, 0, 0)))).toEqual(['capture', 'view-start']);
    g.pointerUp(mouse(0, 0, 0));
    g.space = false;
    expect(types(g.pointerDown(mouse(0, 0, 0)))).toEqual(['capture', 'stroke-start']);
  });

  it('pays no heed to the right button', () => {
    const g = new Gestures();
    expect(g.pointerDown(mouse(0, 0, 2))).toEqual([]);
    expect(g.pointerMove(mouse(5, 5, -1))).toEqual([]);
  });

  it('zooms about the cursor with the wheel, faster for a trackpad pinch, not while drawing', () => {
    const g = new Gestures();
    const [out] = g.wheel({ x: 40, y: 50, dy: 100, ctrl: false }) as { type: 'zoom'; factor: number; at: object }[];
    expect(out.type).toBe('zoom');
    expect(out.factor).toBeLessThan(1);
    expect(out.at).toEqual({ x: 40, y: 50 });
    const [inward] = g.wheel({ x: 0, y: 0, dy: -100, ctrl: false }) as { factor: number }[];
    expect(inward.factor).toBeCloseTo(1 / out.factor, 9);
    const [pinch] = g.wheel({ x: 0, y: 0, dy: -10, ctrl: true }) as { factor: number }[];
    expect(pinch.factor).toBeGreaterThan(inward.factor ** 0.1 * 1.01);
    expect(g.wheel({ x: 0, y: 0, dy: 0, ctrl: false })).toEqual([]);
    g.pointerDown(mouse(0, 0));
    expect(g.wheel({ x: 0, y: 0, dy: 100, ctrl: false })).toEqual([]);
  });
});
