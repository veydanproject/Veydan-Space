// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the fingers and the mouse mean in the «Текст» tab, apart from the
// page: pointer events go in with what lies under them, what to do comes out.
// A tap on an empty spot adds a text (or only lets the selected one go); a
// tap on a text selects it, and a tap on the selected one, or a double tap,
// opens its words. A finger on a text drags it; two fingers on a text, or
// anywhere while one is selected, scale and turn it; two fingers elsewhere
// zoom the view. The handle of the frame scales and turns it for a mouse.
// Every gesture on a text ends in one `end` (one step of the history), or a
// `cancel` that puts it back.

import { pinch, type Pinch } from './geometry';
import type { PointerIn, WheelIn } from './gestures';
import type { Point } from './types';

/** What moves less than this, in CSS pixels, is a tap. */
export const TAP_PX = 6;
/** Two taps on one text closer than this in time and way are a double tap. */
export const DOUBLE_MS = 350;
export const DOUBLE_PX = 24;

/** What the machine asks of the stage: the text under a point (the top-most), and the one selected. */
export interface TextWorld {
  hit(p: Point): number | null;
  /** Whether a point of the stage lies on the picture (a tap on the dark round it adds nothing). */
  inside(p: Point): boolean;
  selected: number | null;
}

export type TextAction =
  | { type: 'capture'; id: number }
  | { type: 'select'; id: number | null }
  | { type: 'add'; at: Point }
  | { type: 'edit'; id: number }
  /** The text dragged from where the finger went down to where it is. */
  | { type: 'drag'; id: number; from: Point; to: Point }
  /** Two fingers took the text: what it is now is where `pinch` starts from. */
  | { type: 'pinch-start'; id: number }
  | { type: 'pinch'; id: number; g: Pinch }
  /** The frame's handle went from `from` to `to`: the text scales and turns about its centre. */
  | { type: 'handle'; id: number; from: Point; to: Point }
  /** The wheel over the selected text. */
  | { type: 'scale'; id: number; factor: number }
  | { type: 'end' }
  | { type: 'cancel' }
  | { type: 'view-start' }
  | { type: 'view'; scale: number; from: Point; to: Point }
  | { type: 'zoom'; factor: number; at: Point };

type Mode =
  | { k: 'idle' }
  /** A pointer is down and has not moved enough to be anything but a tap yet. */
  | { k: 'press'; pid: number; id: number | null; p0: Point; wasSelected: boolean }
  | { k: 'drag'; pid: number; id: number; p0: Point }
  | { k: 'pan'; pid: number; p0: Point }
  | { k: 'pinchText'; id: number; a: number; b: number; a0: Point; b0: Point }
  | { k: 'pinchView'; a: number; b: number; a0: Point; b0: Point }
  | { k: 'handle'; pid: number; id: number; p0: Point }
  | { k: 'wait' };

const far = (a: Point, b: Point, d: number) => Math.hypot(a.x - b.x, a.y - b.y) > d;

export class TextGestures {
  private mode: Mode = { k: 'idle' };
  private readonly down = new Map<number, Point>();
  private lastTap: { id: number; t: number; p: Point } | null = null;
  /** Space held: a press drags the view. */
  space = false;

  /** Whether a gesture is under way. */
  get busy(): boolean {
    return this.mode.k !== 'idle';
  }

  pointerDown(e: PointerIn, w: TextWorld): TextAction[] {
    if (e.kind === 'mouse' && e.button !== 0 && e.button !== 1) return [];
    const p = { x: e.x, y: e.y };
    const m = this.mode;
    if (m.k === 'idle') {
      this.down.set(e.id, p);
      if (e.button === 1 || this.space) {
        this.mode = { k: 'pan', pid: e.id, p0: p };
        return [{ type: 'capture', id: e.id }, { type: 'view-start' }];
      }
      const id = w.hit(p);
      this.mode = { k: 'press', pid: e.id, id, p0: p, wasSelected: id !== null && w.selected === id };
      return [{ type: 'capture', id: e.id }];
    }
    if (e.kind !== 'touch' || (m.k !== 'press' && m.k !== 'drag' && m.k !== 'pan')) return [];
    this.down.set(e.id, p);
    const first = this.down.get(m.pid)!;
    const onText = m.k === 'drag' ? m.id : m.k === 'press' ? m.id : null;
    const target = onText ?? w.selected;
    if (target !== null) {
      this.mode = { k: 'pinchText', id: target, a: m.pid, b: e.id, a0: first, b0: p };
      return [{ type: 'capture', id: e.id }, { type: 'pinch-start', id: target }];
    }
    this.mode = { k: 'pinchView', a: m.pid, b: e.id, a0: first, b0: p };
    return [{ type: 'capture', id: e.id }, { type: 'view-start' }];
  }

  /** A pointer went down on the frame's handle of text `id` (the handle captures it). */
  handleDown(e: PointerIn, id: number): TextAction[] {
    if (this.mode.k !== 'idle') return [];
    const p = { x: e.x, y: e.y };
    this.down.set(e.id, p);
    this.mode = { k: 'handle', pid: e.id, id, p0: p };
    return [];
  }

  pointerMove(e: PointerIn): TextAction[] {
    if (!this.down.has(e.id)) return [];
    const p = { x: e.x, y: e.y };
    this.down.set(e.id, p);
    const m = this.mode;
    switch (m.k) {
      case 'press':
        if (e.id !== m.pid || !far(p, m.p0, TAP_PX)) return [];
        if (m.id !== null) {
          this.mode = { k: 'drag', pid: m.pid, id: m.id, p0: m.p0 };
          return [{ type: 'drag', id: m.id, from: m.p0, to: p }];
        }
        this.mode = { k: 'pan', pid: m.pid, p0: m.p0 };
        return [{ type: 'view-start' }, { type: 'view', scale: 1, from: m.p0, to: p }];
      case 'drag':
        return e.id === m.pid ? [{ type: 'drag', id: m.id, from: m.p0, to: p }] : [];
      case 'pan':
        return e.id === m.pid ? [{ type: 'view', scale: 1, from: m.p0, to: p }] : [];
      case 'handle':
        return e.id === m.pid ? [{ type: 'handle', id: m.id, from: m.p0, to: p }] : [];
      case 'pinchText':
      case 'pinchView': {
        if (e.id !== m.a && e.id !== m.b) return [];
        const g = pinch(m.a0, m.b0, this.down.get(m.a)!, this.down.get(m.b)!);
        return m.k === 'pinchText' ? [{ type: 'pinch', id: m.id, g }] : [{ type: 'view', scale: g.scale, from: g.from, to: g.to }];
      }
      default:
        return [];
    }
  }

  pointerUp(e: PointerIn, w: TextWorld): TextAction[] {
    if (!this.down.has(e.id)) return [];
    const m = this.mode;
    this.down.delete(e.id);
    const rest = () => (this.mode = this.down.size > 0 ? { k: 'wait' } : { k: 'idle' });
    if (m.k === 'press' && e.id === m.pid) {
      rest();
      const p = { x: e.x, y: e.y };
      if (m.id === null) {
        this.lastTap = null;
        if (w.selected !== null) return [{ type: 'select', id: null }];
        return w.inside(m.p0) ? [{ type: 'add', at: m.p0 }] : [];
      }
      const last = this.lastTap;
      const double = last !== null && last.id === m.id && e.t - last.t < DOUBLE_MS && !far(last.p, p, DOUBLE_PX);
      if (double || m.wasSelected) {
        this.lastTap = null;
        return [{ type: 'edit', id: m.id }];
      }
      this.lastTap = { id: m.id, t: e.t, p };
      return [{ type: 'select', id: m.id }];
    }
    if ((m.k === 'drag' || m.k === 'handle') && e.id === m.pid) {
      rest();
      return [{ type: 'end' }];
    }
    if (m.k === 'pinchText' && (e.id === m.a || e.id === m.b)) {
      rest();
      return [{ type: 'end' }];
    }
    if ((m.k === 'pinchView' && (e.id === m.a || e.id === m.b)) || (m.k === 'pan' && e.id === m.pid)) {
      rest();
      return [];
    }
    if (m.k === 'wait' && this.down.size === 0) this.mode = { k: 'idle' };
    return [];
  }

  /** The system took a pointer: a gesture on a text is put back as it was. */
  pointerCancel(e: PointerIn): TextAction[] {
    if (!this.down.has(e.id)) return [];
    const m = this.mode;
    this.down.delete(e.id);
    this.lastTap = null;
    const moving = m.k === 'drag' || m.k === 'handle' || m.k === 'pinchText';
    this.mode = this.down.size > 0 ? { k: 'wait' } : { k: 'idle' };
    return moving ? [{ type: 'cancel' }] : [];
  }

  /** The wheel scales the selected text under the cursor, else zooms the view. */
  wheel(wh: WheelIn, w: TextWorld): TextAction[] {
    if (wh.dy === 0 || (this.mode.k !== 'idle' && this.mode.k !== 'wait')) return [];
    const factor = Math.exp(-wh.dy * (wh.ctrl ? 0.01 : 0.002));
    const at = { x: wh.x, y: wh.y };
    if (w.selected !== null && w.hit(at) === w.selected) return [{ type: 'scale', id: w.selected, factor }];
    return [{ type: 'zoom', factor, at }];
  }
}
