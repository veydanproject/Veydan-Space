// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { CROP_MIN_SCREEN, cropDragged, cropKeyed, cropStep, frameRect, handleAt, keptAt, whole } from './crop';
import { fit, type CropHandle, type Fit } from './geometry';
import { CROP_MIN, newDoc, outSize } from './model';
import type { Doc, Rect, Turn } from './types';

const TURNS: Turn[] = [0, 90, 180, 270];
const HANDLES: CropHandle[] = ['n', 's', 'e', 'w', 'ne', 'nw', 'se', 'sw', 'move'];
const F: Fit = { scale: 2, x: 10, y: 20 };

function doc(turn: Turn, crop: Rect = { x: 100, y: 80, w: 120, h: 90 }): Doc {
  return { ...newDoc({ w: 400, h: 300 }), crop, turn };
}

const near = (a: Rect, b: Rect) => {
  for (const k of ['x', 'y', 'w', 'h'] as const) expect(a[k]).toBeCloseTo(b[k], 6);
};

describe('the whole picture and the frame on it', () => {
  it('shows the whole source turned as the document is, with its items', () => {
    const d = { ...doc(90), items: [{ kind: 'stroke' as const, id: 1, ink: 'pen' as const, color: '#fff', width: 2, points: [] }] };
    const all = whole(d);
    expect(all.crop).toEqual({ x: 0, y: 0, w: 400, h: 300 });
    expect(all.turn).toBe(90);
    expect(all.items).toBe(d.items);
    const plain = newDoc({ w: 400, h: 300 });
    expect(whole(plain)).toBe(plain);
  });

  it('puts the kept part where it lies on the turned picture, its sides swapped at a quarter turn', () => {
    // Unturned: the crop scaled and moved by the fit.
    near(frameRect(doc(0), F), { x: 10 + 200, y: 20 + 160, w: 240, h: 180 });
    // A quarter clockwise: the source's left edge is the top, its top the right.
    near(frameRect(doc(90), F), { x: 10 + (300 - 170) * 2, y: 20 + 100 * 2, w: 180, h: 240 });
    near(frameRect(doc(180), F), { x: 10 + (400 - 220) * 2, y: 20 + (300 - 170) * 2, w: 240, h: 180 });
    near(frameRect(doc(270), F), { x: 10 + 80 * 2, y: 20 + (400 - 220) * 2, w: 180, h: 240 });
  });
});

describe('the handle a finger takes', () => {
  const fr: Rect = { x: 100, y: 100, w: 200, h: 120 };

  it('takes a corner, a side, the inside, or nothing', () => {
    expect(handleAt({ x: 102, y: 98 }, fr)).toBe('nw');
    expect(handleAt({ x: 315, y: 230 }, fr)).toBe('se');
    expect(handleAt({ x: 200, y: 95 }, fr)).toBe('n');
    expect(handleAt({ x: 200, y: 230 }, fr)).toBe('s');
    expect(handleAt({ x: 90, y: 160 }, fr)).toBe('w');
    expect(handleAt({ x: 305, y: 160 }, fr)).toBe('e');
    expect(handleAt({ x: 200, y: 160 }, fr)).toBe('move');
    expect(handleAt({ x: 200, y: 60 }, fr)).toBeNull();
    expect(handleAt({ x: 60, y: 60 }, fr)).toBeNull();
  });

  it('gives the corner where a corner and a side are both in reach', () => {
    // 15 px along the top from the corner and 5 px under it: the side is nearer, the corner wins.
    expect(handleAt({ x: 285, y: 105 }, fr)).toBe('ne');
    expect(handleAt({ x: 115, y: 214 }, fr)).toBe('sw');
  });

  it('leaves the middle half of a tiny frame to the move', () => {
    const tiny: Rect = { x: 100, y: 100, w: 30, h: 30 };
    expect(handleAt({ x: 115, y: 115 }, tiny)).toBe('move');
    expect(handleAt({ x: 108, y: 115 }, tiny)).toBe('move');
    expect(handleAt({ x: 106, y: 115 }, tiny)).toBe('w');
    // Outside it the handles keep their whole reach.
    expect(handleAt({ x: 80, y: 115 }, tiny)).toBe('w');
    expect(handleAt({ x: 85, y: 85 }, tiny)).toBe('nw');
  });
});

describe('a drag of the frame', () => {
  const d = { x: 6, y: -4 };

  it('moves the sides seen held, and only them, at every turn', () => {
    for (const turn of TURNS) {
      for (const seen of HANDLES) {
        const dc = doc(turn);
        const before = frameRect(dc, F);
        const after = frameRect({ ...dc, crop: cropDragged(dc, dc.crop, seen, d, F.scale) }, F);
        const all = seen === 'move';
        const l = all || seen.includes('w') ? d.x : 0;
        const r = all || seen.includes('e') ? d.x : 0;
        const t = all || seen.includes('n') ? d.y : 0;
        const b = all || seen.includes('s') ? d.y : 0;
        const want = { x: before.x + l, y: before.y + t, w: before.w + r - l, h: before.h + b - t };
        try {
          near(after, want);
        } catch (e) {
          throw new Error(`turn ${turn}, handle ${seen}: ${(e as Error).message}`);
        }
      }
    }
  });

  it('stops a side at the least size from the one opposite', () => {
    for (const turn of TURNS) {
      const dc = doc(turn);
      const before = frameRect(dc, F);
      const after = frameRect({ ...dc, crop: cropDragged(dc, dc.crop, 'e', { x: -5000, y: 0 }, F.scale) }, F);
      expect(after.x).toBeCloseTo(before.x, 6);
      expect(after.w).toBeCloseTo(CROP_MIN * F.scale, 6);
    }
  });

  it('keeps the frame no smaller on the screen than two corner marks and room between', () => {
    const dc = doc(90);
    const small = 0.2; // a large photo on a phone
    const fs: Fit = { scale: small, x: 0, y: 0 };
    const after = frameRect({ ...dc, crop: cropDragged(dc, dc.crop, 's', { x: 0, y: -5000 }, small) }, fs);
    expect(after.h).toBeCloseTo(CROP_MIN_SCREEN, 6);
    expect(CROP_MIN * small).toBeLessThan(CROP_MIN_SCREEN);
  });

  it('keeps the frame inside the picture', () => {
    for (const turn of TURNS) {
      const dc = doc(turn);
      const all = fit(outSize(whole(dc)), { w: 2000, h: 2000 });
      const pic = { x: all.x, y: all.y, w: outSize(whole(dc)).w * all.scale, h: outSize(whole(dc)).h * all.scale };
      const moved = frameRect({ ...dc, crop: cropDragged(dc, dc.crop, 'move', { x: 9000, y: 9000 }, all.scale) }, all);
      expect(moved.x + moved.w).toBeCloseTo(pic.x + pic.w, 6);
      expect(moved.y + moved.h).toBeCloseTo(pic.y + pic.h, 6);
      const grown = frameRect({ ...dc, crop: cropDragged(dc, dc.crop, 'nw', { x: -9000, y: -9000 }, all.scale) }, all);
      expect(grown.x).toBeCloseTo(pic.x, 6);
      expect(grown.y).toBeCloseTo(pic.y, 6);
    }
  });
});

describe('the keys on the frame', () => {
  it('move the frame the way the arrow points on the screen, and with Shift its bottom-right corner', () => {
    for (const turn of TURNS) {
      const dc = doc(turn);
      const k = cropStep(dc) * F.scale;
      const before = frameRect(dc, F);
      const right = frameRect({ ...dc, crop: cropKeyed(dc, 'ArrowRight', false)! }, F);
      near(right, { ...before, x: before.x + k });
      const up = frameRect({ ...dc, crop: cropKeyed(dc, 'ArrowUp', false)! }, F);
      near(up, { ...before, y: before.y - k });
      const taller = frameRect({ ...dc, crop: cropKeyed(dc, 'ArrowDown', true)! }, F);
      near(taller, { ...before, h: before.h + k });
      const narrower = frameRect({ ...dc, crop: cropKeyed(dc, 'ArrowLeft', true)! }, F);
      near(narrower, { ...before, w: before.w - k });
    }
    expect(cropKeyed(doc(0), 'Enter', false)).toBeNull();
    expect(cropStep(doc(0))).toBe(4);
  });
});

describe('a text kept inside the cut', () => {
  it('has its centre brought inside the kept part, and left where it is when inside', () => {
    const c = { x: 100, y: 80, w: 120, h: 90 };
    expect(keptAt({ x: 50, y: 300 }, c)).toEqual({ x: 100, y: 170 });
    expect(keptAt({ x: 150, y: 100 }, c)).toEqual({ x: 150, y: 100 });
  });
});
