// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { PointerIn } from './gestures';
import { DOUBLE_MS, TAP_PX, TextGestures, type TextWorld } from './textGestures';

// Text 7 lies left of x = 100; nothing lies right of it.
// The picture lies left of x 500; a text sits left of x 100.
const world = (selected: number | null = null): TextWorld => ({ hit: (p) => (p.x < 100 ? 7 : null), inside: (p) => p.x < 500, selected });
const touch = (id: number, x: number, y: number, t = 0): PointerIn => ({ id, kind: 'touch', button: 0, x, y, t });
const mouse = (x: number, y: number, t = 0, button = 0): PointerIn => ({ id: 1, kind: 'mouse', button, x, y, t });
const types = (a: { type: string }[]) => a.map((x) => x.type);

function tap(g: TextGestures, w: TextWorld, x: number, y: number, t = 0) {
  g.pointerDown(mouse(x, y, t), w);
  return g.pointerUp(mouse(x, y, t + 50), w);
}

describe('a tap', () => {
  it('on an empty spot adds a text there, or only lets the selected one go', () => {
    const g = new TextGestures();
    expect(tap(g, world(), 300, 40)).toEqual([{ type: 'add', at: { x: 300, y: 40 } }]);
    expect(tap(g, world(7), 300, 40)).toEqual([{ type: 'select', id: null }]);
    // Beside the picture: nothing is added, a selection is still dropped.
    expect(tap(g, world(), 600, 40)).toEqual([]);
    expect(tap(g, world(7), 600, 40)).toEqual([{ type: 'select', id: null }]);
  });

  it('on a text selects it; on the selected one opens its words', () => {
    const g = new TextGestures();
    expect(tap(g, world(), 50, 50)).toEqual([{ type: 'select', id: 7 }]);
    expect(tap(g, world(7), 50, 50, 1000)).toEqual([{ type: 'edit', id: 7 }]);
  });

  it('twice quickly on a text opens its words, slowly only selects it again', () => {
    const g = new TextGestures();
    expect(tap(g, world(), 50, 50, 0)).toEqual([{ type: 'select', id: 7 }]);
    expect(tap(g, world(), 52, 50, DOUBLE_MS - 100)).toEqual([{ type: 'edit', id: 7 }]);
    const slow = new TextGestures();
    tap(slow, world(), 50, 50, 0);
    expect(tap(slow, world(), 50, 50, DOUBLE_MS + 100)).toEqual([{ type: 'select', id: 7 }]);
  });

  it('is still a tap after a move shorter than the threshold', () => {
    const g = new TextGestures();
    g.pointerDown(mouse(50, 50), world());
    expect(g.pointerMove(mouse(50 + TAP_PX - 1, 50, 10, -1))).toEqual([]);
    expect(g.pointerUp(mouse(50 + TAP_PX - 1, 50, 20), world())).toEqual([{ type: 'select', id: 7 }]);
  });

  it('pays no heed to the right button', () => {
    const g = new TextGestures();
    expect(g.pointerDown(mouse(50, 50, 0, 2), world())).toEqual([]);
    expect(g.pointerUp(mouse(50, 50, 10, 2), world())).toEqual([]);
  });
});

describe('one finger or the mouse moving', () => {
  it('drags a text from where it went down, and ends in one step', () => {
    const g = new TextGestures();
    expect(g.pointerDown(mouse(50, 50), world())).toEqual([{ type: 'capture', id: 1 }]);
    expect(g.pointerMove(mouse(70, 60, 10, -1))).toEqual([{ type: 'drag', id: 7, from: { x: 50, y: 50 }, to: { x: 70, y: 60 } }]);
    expect(g.pointerMove(mouse(80, 65, 20, -1))).toEqual([{ type: 'drag', id: 7, from: { x: 50, y: 50 }, to: { x: 80, y: 65 } }]);
    expect(g.pointerUp(mouse(80, 65, 30), world())).toEqual([{ type: 'end' }]);
    expect(g.busy).toBe(false);
  });

  it('moves the view on an empty spot', () => {
    const g = new TextGestures();
    g.pointerDown(mouse(300, 50), world());
    expect(g.pointerMove(mouse(320, 50, 10, -1))).toEqual([{ type: 'view-start' }, { type: 'view', scale: 1, from: { x: 300, y: 50 }, to: { x: 320, y: 50 } }]);
    expect(g.pointerUp(mouse(320, 50, 20), world())).toEqual([]);
  });

  it('puts a dragged text back when the system takes the pointer', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 50, 50), world());
    g.pointerMove(touch(1, 80, 50, 10));
    expect(g.pointerCancel(touch(1, 80, 50, 20))).toEqual([{ type: 'cancel' }]);
    expect(g.busy).toBe(false);
    const press = new TextGestures();
    press.pointerDown(touch(1, 50, 50), world());
    expect(press.pointerCancel(touch(1, 50, 50, 20))).toEqual([]);
  });
});

describe('two fingers', () => {
  it('on a text scale and turn it, from the pair as it landed', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 50, 50), world());
    expect(g.pointerDown(touch(2, 150, 50, 30), world())).toEqual([{ type: 'capture', id: 2 }, { type: 'pinch-start', id: 7 }]);
    const [a] = g.pointerMove(touch(2, 50, 150, 40)) as { type: string; id: number; g: { scale: number; angle: number } }[];
    expect(a.type).toBe('pinch');
    expect(a.id).toBe(7);
    expect(a.g.scale).toBe(1);
    expect(a.g.angle).toBeCloseTo(Math.PI / 2, 9);
    expect(g.pointerUp(touch(1, 50, 50, 50), world())).toEqual([{ type: 'end' }]);
    // The finger left down does nothing until every finger is up.
    expect(g.pointerMove(touch(2, 60, 160, 60))).toEqual([]);
    expect(g.pointerUp(touch(2, 60, 160, 70), world())).toEqual([]);
    expect(g.busy).toBe(false);
  });

  it('take over a drag under way, from where the text has got to', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 50, 50), world());
    g.pointerMove(touch(1, 70, 50, 10));
    expect(types(g.pointerDown(touch(2, 170, 50, 20), world()))).toEqual(['capture', 'pinch-start']);
    expect(types(g.pointerMove(touch(1, 60, 50, 30)))).toEqual(['pinch']);
  });

  it('anywhere while a text is selected take that text', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 300, 50), world(7));
    expect(g.pointerDown(touch(2, 400, 50, 10), world(7))).toEqual([{ type: 'capture', id: 2 }, { type: 'pinch-start', id: 7 }]);
  });

  it('on an empty spot with nothing selected zoom the view', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 300, 50), world());
    expect(types(g.pointerDown(touch(2, 400, 50, 10), world()))).toEqual(['capture', 'view-start']);
    const [v] = g.pointerMove(touch(2, 500, 50, 20)) as { type: string; scale: number }[];
    expect(v).toMatchObject({ type: 'view', scale: 2 });
    expect(g.pointerUp(touch(2, 500, 50, 30), world())).toEqual([]);
  });

  it('a pinch dropped by the system puts the text back', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 50, 50), world());
    g.pointerDown(touch(2, 150, 50, 10), world());
    expect(g.pointerCancel(touch(2, 150, 50, 20))).toEqual([{ type: 'cancel' }]);
  });
});

describe('the frame’s handle', () => {
  it('scales and turns the text as it is dragged, and ends in one step', () => {
    const g = new TextGestures();
    expect(g.handleDown(mouse(120, 80), 7)).toEqual([]);
    expect(g.pointerMove(mouse(140, 100, 10, -1))).toEqual([{ type: 'handle', id: 7, from: { x: 120, y: 80 }, to: { x: 140, y: 100 } }]);
    expect(g.pointerUp(mouse(140, 100, 20), world(7))).toEqual([{ type: 'end' }]);
  });

  it('is not taken while another gesture runs', () => {
    const g = new TextGestures();
    g.pointerDown(touch(1, 50, 50), world());
    expect(g.handleDown(touch(2, 120, 80), 7)).toEqual([]);
    expect(g.pointerMove(touch(2, 140, 100, 10))).toEqual([]);
  });
});

describe('the wheel', () => {
  it('scales the selected text under the cursor, and zooms anywhere else', () => {
    const g = new TextGestures();
    const [s] = g.wheel({ x: 50, y: 50, dy: -100, ctrl: false }, world(7)) as { type: string; id: number; factor: number }[];
    expect(s.type).toBe('scale');
    expect(s.id).toBe(7);
    expect(s.factor).toBeGreaterThan(1);
    expect(types(g.wheel({ x: 300, y: 50, dy: -100, ctrl: false }, world(7)))).toEqual(['zoom']);
    expect(types(g.wheel({ x: 50, y: 50, dy: -100, ctrl: false }, world()))).toEqual(['zoom']);
  });
});
