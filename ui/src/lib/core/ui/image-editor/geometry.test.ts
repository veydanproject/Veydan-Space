// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import {
  arrowHead,
  corners,
  type CropHandle,
  curve,
  dragCrop,
  fit,
  fromOut,
  inBox,
  pinch,
  pinched,
  snapAngle,
  toOut,
  turnedHandle,
  turnedVector,
} from './geometry';
import { cropTo, newDoc, outSize, turnBy } from './model';
import type { Doc, Point, Rect, Turn } from './types';

const TURNS: Turn[] = [0, 90, 180, 270];
const turned = (d: Doc, t: Turn) => {
  for (let i = 0; i < t / 90; i++) d = turnBy(d, 1);
  return d;
};
const near = (a: Point, b: Point) => {
  expect(a.x).toBeCloseTo(b.x, 9);
  expect(a.y).toBeCloseTo(b.y, 9);
};

describe('the picture that leaves', () => {
  const cropped = cropTo(newDoc({ w: 800, h: 600 }), { x: 30, y: 40, w: 200, h: 100 });

  it('starts at the corner of the crop', () => {
    expect(toOut(cropped, { x: 30, y: 40 })).toEqual({ x: 0, y: 0 });
    expect(toOut(cropped, { x: 230, y: 140 })).toEqual({ x: 200, y: 100 });
  });

  it('turns the corners of the crop clockwise', () => {
    // The top-left of the kept part goes to the top-right at 90, the bottom-right at 180, the bottom-left at 270.
    expect(toOut(turned(cropped, 90), { x: 30, y: 40 })).toEqual({ x: 100, y: 0 });
    expect(toOut(turned(cropped, 180), { x: 30, y: 40 })).toEqual({ x: 200, y: 100 });
    expect(toOut(turned(cropped, 270), { x: 30, y: 40 })).toEqual({ x: 0, y: 200 });
  });

  it('keeps every corner of the crop on a corner of what leaves', () => {
    for (const t of TURNS) {
      const d = turned(cropped, t);
      const { w, h } = outSize(d);
      const got = [
        toOut(d, { x: 30, y: 40 }), toOut(d, { x: 230, y: 40 }), toOut(d, { x: 230, y: 140 }), toOut(d, { x: 30, y: 140 }),
      ].map((p) => `${p.x},${p.y}`).sort();
      expect(got).toEqual([`0,0`, `0,${h}`, `${w},0`, `${w},${h}`].sort());
    }
  });

  it('comes back to the same point both ways at every turn', () => {
    const pts = [{ x: 0, y: 0 }, { x: 13.5, y: 77.25 }, { x: 200, y: 50 }, { x: -20, y: 300 }];
    for (const t of TURNS) {
      const d = turned(cropped, t);
      for (const p of pts) {
        near(toOut(d, fromOut(d, p)), p);
        near(fromOut(d, toOut(d, p)), p);
      }
    }
  });
});

describe('the fit on the stage', () => {
  it('is the largest scale that fits, centred', () => {
    expect(fit({ w: 1000, h: 500 }, { w: 500, h: 500 })).toEqual({ scale: 0.5, x: 0, y: 125 });
    expect(fit({ w: 1000, h: 500 }, { w: 500, h: 500 }, 50)).toEqual({ scale: 0.4, x: 50, y: 150 });
  });

  it('never blows a small picture up more than 8 times', () => {
    expect(fit({ w: 10, h: 10 }, { w: 1000, h: 1000 })).toEqual({ scale: 8, x: 460, y: 460 });
  });
});

describe('the line through a stroke', () => {
  const p = [{ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 10 }, { x: 20, y: 10 }];

  it('is a dot for one point and nothing for none', () => {
    expect(curve([p[0]])).toEqual({ start: p[0], segments: [] });
    expect(curve([]).segments).toEqual([]);
  });

  it('is straight for two points', () => {
    expect(curve([p[0], p[1]])).toEqual({ start: p[0], segments: [{ c: p[0], to: p[1] }] });
  });

  it('runs through the midpoints and ends on the last point', () => {
    expect(curve(p)).toEqual({
      start: p[0],
      segments: [
        { c: p[1], to: { x: 10, y: 5 } },
        { c: p[2], to: p[3] },
      ],
    });
    const many = Array.from({ length: 20 }, (_, i) => ({ x: i, y: (i % 3) * 4 }));
    const c = curve(many);
    expect(c.segments.length).toBe(18);
    expect(c.segments[c.segments.length - 1].to).toBe(many[19]);
  });
});

describe('the head of an arrow', () => {
  it('points along the stroke with barbs 4 widths long, 28° off', () => {
    const h = arrowHead([{ x: 0, y: 0 }, { x: 50, y: 0 }, { x: 100, y: 0 }], 5)!;
    const a = (28 * Math.PI) / 180;
    expect(h[0]).toEqual({ x: 100, y: 0 });
    near(h[1], { x: 100 - 20 * Math.cos(a), y: -20 * Math.sin(a) });
    near(h[2], { x: 100 - 20 * Math.cos(a), y: 20 * Math.sin(a) });
  });

  it('takes its direction from 3 widths back, not from the last wobble', () => {
    const h = arrowHead([{ x: 0, y: 0 }, { x: 100, y: 0 }, { x: 101, y: 1 }], 5)!;
    // From (0, 0): the 1.4 px wobble at the end is less than 15 px.
    const dir = Math.atan2(1, 101);
    const back = Math.atan2(h[0].y - (h[1].y + h[2].y) / 2, h[0].x - (h[1].x + h[2].x) / 2);
    expect(back).toBeCloseTo(dir, 9);
  });

  it('is none for a stroke with no length', () => {
    expect(arrowHead([], 5)).toBeNull();
    expect(arrowHead([{ x: 3, y: 3 }], 5)).toBeNull();
    expect(arrowHead([{ x: 3, y: 3 }, { x: 3, y: 3 }, { x: 3, y: 3 }], 5)).toBeNull();
  });

  it('finds a direction in a stroke that comes back to where it began', () => {
    const h = arrowHead([{ x: 0, y: 0 }, { x: 40, y: 0 }, { x: 0, y: 0 }], 5)!;
    near(h[0], { x: 0, y: 0 });
    expect(h[1].x).toBeGreaterThan(0);
  });
});

describe('the box of a text', () => {
  it('has its corners clockwise from the top-left, turned about its centre', () => {
    expect(corners({ x: 50, y: 50 }, { w: 100, h: 20 }, 1, 0)).toEqual([
      { x: 0, y: 40 }, { x: 100, y: 40 }, { x: 100, y: 60 }, { x: 0, y: 60 },
    ]);
    const c = corners({ x: 50, y: 50 }, { w: 100, h: 20 }, 1, Math.PI / 2);
    near(c[0], { x: 60, y: 0 });
    near(c[1], { x: 60, y: 100 });
    near(c[2], { x: 40, y: 100 });
    near(c[3], { x: 40, y: 0 });
  });

  it('holds what lies on the turned box, and a little around it with slop', () => {
    const at = { x: 0, y: 0 };
    const box = { w: 100, h: 20 };
    expect(inBox({ x: 40, y: 0 }, at, box, 1, 0)).toBe(true);
    expect(inBox({ x: 0, y: 40 }, at, box, 1, 0)).toBe(false);
    // Stood on end: the long side is now up and down.
    expect(inBox({ x: 0, y: 40 }, at, box, 1, Math.PI / 2)).toBe(true);
    expect(inBox({ x: 40, y: 0 }, at, box, 1, Math.PI / 2)).toBe(false);
    expect(inBox({ x: 40, y: 0 }, at, box, 1, Math.PI / 2, 35)).toBe(true);
    expect(inBox({ x: 0, y: 90 }, at, box, 2, Math.PI / 2)).toBe(true);
    // Turned 45°: the end of the long side lies on the diagonal.
    expect(inBox({ x: 30, y: 30 }, at, box, 1, Math.PI / 4)).toBe(true);
    expect(inBox({ x: 30, y: -30 }, at, box, 1, Math.PI / 4)).toBe(false);
  });
});

describe('two fingers', () => {
  it('measure how far they spread and turned, and where their middle went', () => {
    const g = pinch({ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 10 }, { x: 10, y: 30 });
    expect(g.scale).toBe(2);
    expect(g.angle).toBeCloseTo(Math.PI / 2, 12);
    expect(g.from).toEqual({ x: 5, y: 0 });
    expect(g.to).toEqual({ x: 10, y: 20 });
  });

  it('give a half turn as π, never -π', () => {
    expect(pinch({ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 0 }, { x: 0, y: 0 }).angle).toBe(Math.PI);
    expect(pinch({ x: 0, y: 0 }, { x: 10, y: 1 }, { x: 0, y: 0 }, { x: 10, y: -1 }).angle).toBeLessThan(0);
  });

  it('on one spot neither scale nor turn', () => {
    const g = pinch({ x: 5, y: 5 }, { x: 5, y: 5 }, { x: 0, y: 0 }, { x: 10, y: 10 });
    expect(g).toEqual({ scale: 1, angle: 0, from: { x: 5, y: 5 }, to: { x: 5, y: 5 } });
  });

  it('carry a text about their middle', () => {
    const item = { at: { x: 10, y: 0 }, scale: 1, angle: 0.25 };
    const g = { scale: 2, angle: Math.PI / 2, from: { x: 0, y: 0 }, to: { x: 5, y: 5 } };
    const r = pinched(item, g);
    near(r.at, { x: 5, y: 25 });
    expect(r.scale).toBe(2);
    expect(r.angle).toBeCloseTo(0.25 + Math.PI / 2, 12);
    expect(pinched(item, { scale: 1, angle: 0, from: { x: 3, y: 3 }, to: { x: 3, y: 3 } })).toEqual(item);
  });

  it('stop at the limits of the scale and keep the text under them', () => {
    const item = { at: { x: 10, y: 0 }, scale: 1, angle: 0 };
    const r = pinched(item, { scale: 100, angle: 0, from: { x: 0, y: 0 }, to: { x: 0, y: 0 } });
    expect(r.scale).toBe(12);
    near(r.at, { x: 120, y: 0 });
    expect(pinched(item, { scale: 0.001, angle: 0, from: { x: 0, y: 0 }, to: { x: 0, y: 0 } }).scale).toBe(0.2);
    expect(pinched(item, { scale: 3, angle: 0, from: { x: 0, y: 0 }, to: { x: 0, y: 0 } }, { min: 0.5, max: 1.5 }).scale).toBe(1.5);
  });
});

describe('a text laid level', () => {
  it('snaps near a quarter and leaves the rest', () => {
    expect(snapAngle(0.05)).toBe(0);
    expect(snapAngle(-0.02)).toBe(0);
    expect(Object.is(snapAngle(-0.02), -0)).toBe(false);
    expect(snapAngle(Math.PI / 2 + 0.03)).toBe(Math.PI / 2);
    expect(snapAngle(-Math.PI + 0.01)).toBe(-Math.PI);
    expect(snapAngle(0.1)).toBe(0.1);
    expect(snapAngle(0.7, Math.PI / 4, 0.2)).toBe(Math.PI / 4);
    expect(snapAngle(0.3, Math.PI / 4, 0.2)).toBe(0.3);
  });
});

describe('the crop frame', () => {
  const bounds = { w: 100, h: 80 };
  const rect = { x: 20, y: 20, w: 40, h: 30 };
  // Each side as far as it can go out (-) and in (+) from 20..60 × 20..50, with 10 the least side.
  const far = 1000;
  const sides: Record<string, { out: [number, number]; in: [number, number] }> = {
    w: { out: [0, 60], in: [50, 60] },
    e: { out: [20, 100], in: [20, 30] },
    n: { out: [0, 50], in: [40, 50] },
    s: { out: [20, 80], in: [20, 30] },
  };

  it('moves the held sides only, each to the bounds and to the least side', () => {
    const handles: CropHandle[] = ['n', 's', 'e', 'w', 'ne', 'nw', 'se', 'sw'];
    for (const h of handles) {
      for (const way of ['out', 'in'] as const) {
        const sign = (c: string) => ((c === 'w' || c === 'n') === (way === 'out') ? -1 : 1);
        const dx = h.includes('e') ? sign('e') * far : h.includes('w') ? sign('w') * far : 0;
        const dy = h.includes('s') ? sign('s') * far : h.includes('n') ? sign('n') * far : 0;
        const r = dragCrop(rect, h, { x: dx, y: dy }, bounds, 10);
        const ew = h.includes('e') ? sides.e[way] : h.includes('w') ? sides.w[way] : [20, 60];
        const ns = h.includes('s') ? sides.s[way] : h.includes('n') ? sides.n[way] : [20, 50];
        expect([r.x, r.x + r.w, r.y, r.y + r.h], `${h} ${way}`).toEqual([...ew, ...ns]);
      }
    }
  });

  it('ignores the part of a drag across a side it does not hold', () => {
    expect(dragCrop(rect, 'n', { x: 7, y: 5 }, bounds, 10)).toEqual({ x: 20, y: 25, w: 40, h: 25 });
    expect(dragCrop(rect, 'e', { x: 7, y: 5 }, bounds, 10)).toEqual({ x: 20, y: 20, w: 47, h: 30 });
  });

  it('moves the whole frame without leaving the bounds', () => {
    expect(dragCrop(rect, 'move', { x: 5, y: -5 }, bounds, 10)).toEqual({ x: 25, y: 15, w: 40, h: 30 });
    expect(dragCrop(rect, 'move', { x: far, y: far }, bounds, 10)).toEqual({ x: 60, y: 50, w: 40, h: 30 });
    expect(dragCrop(rect, 'move', { x: -far, y: -far }, bounds, 10)).toEqual({ x: 0, y: 0, w: 40, h: 30 });
  });

  it('keeps the whole of a source smaller than the least side', () => {
    const tiny = { w: 8, h: 6 };
    expect(dragCrop({ x: 0, y: 0, w: 8, h: 6 }, 'se', { x: -5, y: -5 }, tiny, 32)).toEqual({ x: 0, y: 0, w: 8, h: 6 });
  });
});

describe('the crop frame on a turned picture', () => {
  it('names the sides as the turn shows them', () => {
    expect(turnedHandle('ne', 0)).toBe('ne');
    expect(turnedHandle('ne', 90)).toBe('nw');
    expect(turnedHandle('e', 90)).toBe('n');
    expect(turnedHandle('n', 90)).toBe('w');
    expect(turnedHandle('ne', 180)).toBe('sw');
    expect(turnedHandle('ne', 270)).toBe('se');
    expect(turnedHandle('move', 270)).toBe('move');
  });

  it('turns a shift both ways', () => {
    for (const t of TURNS) {
      const v = { x: 3, y: -7 };
      expect(turnedVector(turnedVector(v, t), t, true)).toEqual(v);
    }
    expect(turnedVector({ x: 10, y: -5 }, 90, true)).toEqual({ x: -5, y: -10 });
  });

  // The frame as the turned, uncropped picture shows it.
  const source = { w: 100, h: 80 };
  const onScreen = (r: Rect, t: Turn) => {
    const d = turned(newDoc(source), t);
    const ps = [
      { x: r.x, y: r.y }, { x: r.x + r.w, y: r.y }, { x: r.x, y: r.y + r.h }, { x: r.x + r.w, y: r.y + r.h },
    ].map((p) => toOut(d, p));
    const xs = ps.map((p) => p.x);
    const ys = ps.map((p) => p.y);
    return { l: Math.min(...xs), t: Math.min(...ys), r: Math.max(...xs), b: Math.max(...ys) };
  };

  it('moves the sides that are seen held, by the finger', () => {
    const rect = { x: 20, y: 20, w: 40, h: 30 };
    const d = { x: 6, y: -4 };
    const handles: CropHandle[] = ['n', 's', 'e', 'w', 'ne', 'nw', 'se', 'sw', 'move'];
    for (const t of TURNS) {
      for (const h of handles) {
        const before = onScreen(rect, t);
        const after = onScreen(dragCrop(rect, turnedHandle(h, t), turnedVector(d, t, true), source, 10), t);
        const all = h === 'move';
        expect(after, `${h} at ${t}`).toEqual({
          l: before.l + (all || h.includes('w') ? d.x : 0),
          r: before.r + (all || h.includes('e') ? d.x : 0),
          t: before.t + (all || h.includes('n') ? d.y : 0),
          b: before.b + (all || h.includes('s') ? d.y : 0),
        });
      }
    }
  });

  it('at 90 the top-right corner seen moves the top and left of the source', () => {
    const r = dragCrop({ x: 20, y: 20, w: 40, h: 30 }, turnedHandle('ne', 90), turnedVector({ x: 10, y: -5 }, 90, true), source, 10);
    expect(r).toEqual({ x: 15, y: 10, w: 45, h: 40 });
  });
});
