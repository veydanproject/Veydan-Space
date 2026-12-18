// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { toOut } from './geometry';
import { cropTo, newDoc, turnBy } from './model';
import { drawOut, MARKER_ALPHA, paintPlan, paintStroke, strokeBounds, type PaintEnv } from './paint';
import type { Doc, Ink, Item, Stroke, TextItem, Turn } from './types';

const stroke = (id: number, ink: Ink = 'pen', points = [{ x: 10, y: 10 }, { x: 30, y: 12 }, { x: 50, y: 30 }]): Stroke => ({
  kind: 'stroke', id, ink, color: '#ff0000', width: 4, points,
});
const text = (id: number): TextItem => ({
  kind: 'text', id, text: 'hi', color: '#fff', style: 'plain', at: { x: 0, y: 0 }, size: 20, scale: 1, angle: 0,
});

describe('which strokes the paint layer lacks', () => {
  const a = stroke(1);
  const b = stroke(2);
  const c = stroke(3);

  it('paints only the strokes added at the end', () => {
    expect(paintPlan([], [a, b])).toEqual({ repaint: false, add: [a, b] });
    expect(paintPlan([a], [a, b, c])).toEqual({ repaint: false, add: [b, c] });
    expect(paintPlan([a, b], [a, b])).toEqual({ repaint: false, add: [] });
  });

  it('repaints after an undo, a clear or a change in the middle', () => {
    expect(paintPlan([a, b], [a])).toEqual({ repaint: true, add: [a] });
    expect(paintPlan([a, b], [])).toEqual({ repaint: true, add: [] });
    expect(paintPlan([a, b], [a, { ...b }])).toEqual({ repaint: true, add: [a, { ...b }] });
  });

  it('goes by the stroke itself, never by its id', () => {
    // Undo of stroke 2, then a new stroke that took the id 2 again.
    const again = stroke(2, 'marker');
    expect(paintPlan([a, b], [a, again]).repaint).toBe(true);
  });

  it('pays no heed to texts', () => {
    const items: Item[] = [a, text(5), b];
    expect(paintPlan([a, b], items)).toEqual({ repaint: false, add: [] });
    expect(paintPlan(items, [text(5), a, b, c])).toEqual({ repaint: false, add: [c] });
  });
});

describe('the part of the layer a stroke touches', () => {
  it('holds the stroke with room for an arrow head, inside the layer', () => {
    expect(strokeBounds([{ x: 50, y: 50 }, { x: 60, y: 55 }], 2, { w: 100, h: 100 })).toEqual({ x: 40, y: 40, w: 30, h: 25 });
    expect(strokeBounds([{ x: 2, y: 98 }], 4, { w: 100, h: 100 })).toEqual({ x: 0, y: 80, w: 20, h: 20 });
  });
});

// A context that writes down what is done to it.
type Log = string[];
function fake(name: string, log: Log, size = 100) {
  const state: Record<string, unknown> = {};
  const canvas = { width: size, height: size, name: `${name}-canvas` };
  const show = (v: unknown) =>
    typeof v === 'number' ? String(Math.round(v * 100) / 100) : v && typeof v === 'object' && 'name' in v ? String(v.name) : String(v);
  return new Proxy({} as Record<string, unknown>, {
    get(_, k) {
      if (k === 'canvas') return canvas;
      if (typeof k === 'string' && k in state) return state[k];
      return (...args: unknown[]) => log.push(`${name}.${String(k)}(${args.map(show).join(',')})`);
    },
    set(_, k, v) {
      state[k as string] = v;
      log.push(`${name}.${String(k)}=${show(v)}`);
      return true;
    },
  }) as unknown as CanvasRenderingContext2D;
}

function paint(ink: Ink, points?: { x: number; y: number }[]) {
  const log: Log = [];
  const layer = fake('layer', log);
  const scratch = fake('scratch', log);
  const env: PaintEnv = { scratch: () => scratch, blurred: () => ({ name: 'blurred' }) as unknown as CanvasImageSource };
  paintStroke(layer, stroke(1, ink, points), env);
  return log;
}
const at = (log: Log, entry: string) => {
  const i = log.findIndex((l) => l.startsWith(entry));
  expect(i, entry).toBeGreaterThanOrEqual(0);
  return i;
};

describe('a stroke of each ink', () => {
  it('fills the outline of a pen in its colour, on the layer itself', () => {
    const log = paint('pen');
    expect(log).toContain('layer.fillStyle=#ff0000');
    at(log, 'layer.fill(');
    expect(log.some((l) => l.startsWith('scratch.'))).toBe(false);
    expect(log.some((l) => l.includes('globalCompositeOperation'))).toBe(false);
  });

  it('draws an arrow as a round line with a filled head', () => {
    const log = paint('arrow');
    expect(log).toContain('layer.lineCap=round');
    expect(at(log, 'layer.stroke(')).toBeLessThan(at(log, 'layer.fill('));
  });

  it('lays a marker on from the scratch, with its alpha', () => {
    const log = paint('marker');
    const drawn = at(log, 'scratch.stroke(');
    const alpha = at(log, `layer.globalAlpha=${MARKER_ALPHA}`);
    const laid = at(log, 'layer.drawImage(scratch-canvas');
    expect(drawn).toBeLessThan(alpha);
    expect(alpha).toBeLessThan(laid);
    expect(log.some((l) => l.startsWith('layer.stroke('))).toBe(false);
  });

  it('takes the blurred photo through the shape of a blur', () => {
    const log = paint('blur');
    const shape = at(log, 'scratch.stroke(');
    const inside = at(log, 'scratch.globalCompositeOperation=source-in');
    const photo = at(log, 'scratch.drawImage(blurred');
    const laid = at(log, 'layer.drawImage(scratch-canvas');
    expect([shape, inside, photo, laid]).toEqual([...[shape, inside, photo, laid]].sort((a, b) => a - b));
    expect(log.some((l) => l.startsWith('layer.globalAlpha'))).toBe(false);
  });

  it('takes paint away with an eraser, and puts the way of painting back after', () => {
    const log = paint('eraser');
    const out = at(log, 'layer.globalCompositeOperation=destination-out');
    expect(at(log, 'layer.save(')).toBeLessThan(out);
    expect(out).toBeLessThan(at(log, 'layer.stroke('));
    expect(at(log, 'layer.stroke(')).toBeLessThan(at(log, 'layer.restore('));
  });

  it('makes a dot of a stroke of one point', () => {
    // perfect-freehand gives a pen's dot as a round outline of its own.
    const pen = paint('pen', [{ x: 20, y: 20 }]);
    at(pen, 'layer.fill(');
    expect(pen.some((l) => /\.stroke\(/.test(l))).toBe(false);
    for (const ink of ['arrow', 'marker', 'eraser'] as Ink[]) {
      const log = paint(ink, [{ x: 20, y: 20 }]);
      expect(log.some((l) => /\.arc\(20,20,2,/.test(l)), ink).toBe(true);
      expect(log.some((l) => /\.stroke\(/.test(l)), ink).toBe(false);
    }
  });

  it('paints nothing for a stroke with no points', () => {
    expect(paint('pen', [])).toEqual([]);
  });
});

describe('the picture that leaves, drawn', () => {
  // A context that keeps its matrix, to see where the photo's points land.
  function matrixCtx() {
    let m = [1, 0, 0, 1, 0, 0];
    const mul = (a: number, b: number, c: number, d: number, e: number, f: number) => {
      m = [m[0] * a + m[2] * b, m[1] * a + m[3] * b, m[0] * c + m[2] * d, m[1] * c + m[3] * d, m[0] * e + m[2] * f + m[4], m[1] * e + m[3] * f + m[5]];
    };
    const drawn: number[][] = [];
    const ctx = {
      save() {}, restore() {}, beginPath() {}, rect() {}, clip() {},
      scale: (x: number, y: number) => mul(x, 0, 0, y, 0, 0),
      translate: (x: number, y: number) => mul(1, 0, 0, 1, x, y),
      transform: mul,
      drawImage: () => drawn.push([...m]),
    };
    return { ctx: ctx as unknown as CanvasRenderingContext2D, drawn };
  }

  it('puts every point of the source where toOut says, at the scale asked', () => {
    const base = cropTo(newDoc({ w: 800, h: 600 }), { x: 30, y: 40, w: 200, h: 100 });
    for (const turn of [0, 90, 180, 270] as Turn[]) {
      let doc: Doc = base;
      for (let i = 0; i < turn / 90; i++) doc = turnBy(doc, 1);
      const { ctx, drawn } = matrixCtx();
      drawOut(ctx, doc, {} as CanvasImageSource, {} as CanvasImageSource, 0.5);
      expect(drawn.length).toBe(2);
      const [a, b, c, d, e, f] = drawn[0];
      for (const p of [{ x: 30, y: 40 }, { x: 230, y: 140 }, { x: 77, y: 101 }]) {
        const o = toOut(doc, p);
        expect(a * p.x + c * p.y + e).toBeCloseTo(o.x * 0.5, 9);
        expect(b * p.x + d * p.y + f).toBeCloseTo(o.y * 0.5, 9);
      }
    }
  });
});
