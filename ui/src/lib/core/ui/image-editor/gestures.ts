// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the fingers, the mouse and the stylus mean on the picture, apart from
// the page: pointer events go in, what to do comes out. One finger draws; a
// second finger that lands while the stroke is young takes it back and the
// two move and zoom the view; the wheel zooms, the middle button or a held
// Space drags. Points are those of the stage, in CSS pixels.

import { pinch } from './geometry';
import type { Point } from './types';

/** A stroke younger than this, in time or in way, is taken back when a second finger lands. */
export const YOUNG_MS = 200;
export const YOUNG_PX = 12;

export interface PointerIn {
  id: number;
  kind: 'mouse' | 'pen' | 'touch';
  /** The button that went down (0 left, 1 middle, 2 right); -1 on a move. */
  button: number;
  x: number;
  y: number;
  /** Milliseconds, as the event's `timeStamp`. */
  t: number;
  /** A stylus's pressure, 0–1; none for a finger or a mouse. */
  p?: number;
}

export interface WheelIn {
  x: number;
  y: number;
  /** The wheel's vertical turn in pixels (lines and pages already made pixels). */
  dy: number;
  /** A pinch on a trackpad comes as a wheel with Ctrl held: it zooms faster. */
  ctrl: boolean;
}

export type Action =
  | { type: 'capture'; id: number }
  | { type: 'stroke-start'; at: Point & { p?: number } }
  | { type: 'stroke-move'; points: (Point & { p?: number })[] }
  | { type: 'stroke-end' }
  | { type: 'stroke-cancel' }
  /** The view as it is now is where the next `view` actions start from. */
  | { type: 'view-start' }
  /** From the view at `view-start`: zoomed by `scale` with the spot under `from` carried to `to`. */
  | { type: 'view'; scale: number; from: Point; to: Point }
  /** Zoomed by `factor` about `at`. */
  | { type: 'zoom'; factor: number; at: Point };

type Mode =
  | { k: 'idle' }
  | { k: 'draw'; id: number; kind: PointerIn['kind']; t0: number; x0: number; y0: number; far: number }
  | { k: 'pinch'; a: number; b: number; a0: Point; b0: Point }
  | { k: 'pan'; id: number; x0: number; y0: number }
  /** Pointers are still down after a gesture: nothing happens until all are up. */
  | { k: 'wait' };

export class Gestures {
  private mode: Mode = { k: 'idle' };
  private readonly down = new Map<number, Point>();
  /** Space held: a press drags the view instead of drawing. */
  space = false;

  /** Whether a stroke is being drawn. */
  get drawing(): boolean {
    return this.mode.k === 'draw';
  }

  pointerDown(e: PointerIn): Action[] {
    if (e.kind === 'mouse' && e.button !== 0 && e.button !== 1) return [];
    this.down.set(e.id, { x: e.x, y: e.y });
    const m = this.mode;
    if (m.k === 'idle') {
      if (e.button === 1 || this.space) {
        this.mode = { k: 'pan', id: e.id, x0: e.x, y0: e.y };
        return [{ type: 'capture', id: e.id }, { type: 'view-start' }];
      }
      this.mode = { k: 'draw', id: e.id, kind: e.kind, t0: e.t, x0: e.x, y0: e.y, far: 0 };
      return [{ type: 'capture', id: e.id }, { type: 'stroke-start', at: pt(e) }];
    }
    if (m.k === 'draw' && m.kind === 'touch' && e.kind === 'touch') {
      const first = this.down.get(m.id)!;
      if (e.t - m.t0 < YOUNG_MS && m.far < YOUNG_PX) {
        this.mode = { k: 'pinch', a: m.id, b: e.id, a0: first, b0: { x: e.x, y: e.y } };
        return [{ type: 'stroke-cancel' }, { type: 'capture', id: e.id }, { type: 'view-start' }];
      }
    }
    // Any other pointer is let be: a stroke well under way goes on, a pinch stays a pinch.
    return [];
  }

  /** `points` are the coalesced positions of this move (the event's own when there are none). */
  pointerMove(e: PointerIn, points: PointerIn[] = [e]): Action[] {
    if (!this.down.has(e.id)) return [];
    this.down.set(e.id, { x: e.x, y: e.y });
    const m = this.mode;
    if (m.k === 'draw' && e.id === m.id) {
      for (const p of points) m.far = Math.max(m.far, Math.hypot(p.x - m.x0, p.y - m.y0));
      return [{ type: 'stroke-move', points: points.map(pt) }];
    }
    if (m.k === 'pinch' && (e.id === m.a || e.id === m.b)) {
      const g = pinch(m.a0, m.b0, this.down.get(m.a)!, this.down.get(m.b)!);
      return [{ type: 'view', scale: g.scale, from: g.from, to: g.to }];
    }
    if (m.k === 'pan' && e.id === m.id) {
      return [{ type: 'view', scale: 1, from: { x: m.x0, y: m.y0 }, to: { x: e.x, y: e.y } }];
    }
    return [];
  }

  pointerUp(e: PointerIn): Action[] {
    return this.lift(e.id, false);
  }

  /** The system took the pointer (a call, a gesture of the OS): a stroke under way is dropped, not made. */
  pointerCancel(e: PointerIn): Action[] {
    return this.lift(e.id, true);
  }

  wheel(w: WheelIn): Action[] {
    if (this.mode.k === 'draw' || w.dy === 0) return [];
    const k = w.ctrl ? 0.01 : 0.002;
    return [{ type: 'zoom', factor: Math.exp(-w.dy * k), at: { x: w.x, y: w.y } }];
  }

  private lift(id: number, cancelled: boolean): Action[] {
    if (!this.down.delete(id)) return [];
    const m = this.mode;
    const rest = () => (this.mode = this.down.size > 0 ? { k: 'wait' } : { k: 'idle' });
    if (m.k === 'draw' && id === m.id) {
      rest();
      return [{ type: cancelled ? 'stroke-cancel' : 'stroke-end' }];
    }
    if ((m.k === 'pinch' && (id === m.a || id === m.b)) || (m.k === 'pan' && id === m.id)) {
      rest();
      return [];
    }
    if (m.k === 'wait' && this.down.size === 0) this.mode = { k: 'idle' };
    return [];
  }
}

function pt(e: PointerIn): Point & { p?: number } {
  return e.p === undefined ? { x: e.x, y: e.y } : { x: e.x, y: e.y, p: e.p };
}
