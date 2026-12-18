// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The hand of «Обрезка»: one finger or the mouse takes a corner, a side or
// the inside of the frame (crop.ts says which) and moves it; the frame shows
// as a document of its own while the finger is down and is one step when it
// lifts. A second finger, the wheel and the space bar do nothing here: the
// view stays at the fit.

import { cropDragged, frameRect, handleAt } from './crop';
import type { CropHandle } from './geometry';
import type { PointerIn } from './gestures';
import { cropTo } from './model';
import type { Hand, StageCtx } from './stage';
import type { Doc, Point, Rect } from './types';

export interface CropProps {
  ontransient: (doc: Doc | null) => void;
  ondoc: (doc: Doc) => void;
}

const CURSORS: Record<CropHandle, string> = {
  n: 'ns-resize', s: 'ns-resize', e: 'ew-resize', w: 'ew-resize',
  ne: 'nesw-resize', sw: 'nesw-resize', nw: 'nwse-resize', se: 'nwse-resize', move: 'move',
};

export class CropHand implements Hand {
  /** What the finger holds; the grid of thirds shows while it is not null. */
  held = $state<CropHandle | null>(null);
  space = false;
  private pid = -1;
  private p0: Point = { x: 0, y: 0 };
  private doc0: Doc | null = null;
  private rect: Rect | null = null;

  constructor(
    private ctx: StageCtx,
    private p: CropProps,
  ) {}

  get busy() {
    return this.held !== null;
  }

  down(e: PointerIn) {
    if (this.held || (e.kind === 'mouse' && e.button !== 0)) return;
    const doc = this.ctx.doc;
    const h = handleAt({ x: e.x, y: e.y }, frameRect(doc, this.ctx.place()));
    if (!h) return;
    this.ctx.capture(e.id);
    this.pid = e.id;
    this.p0 = { x: e.x, y: e.y };
    this.doc0 = doc;
    this.rect = null;
    this.held = h;
  }

  move(e: PointerIn) {
    if (e.id !== this.pid || !this.held || !this.doc0) return;
    const d0 = this.doc0;
    this.rect = cropDragged(d0, d0.crop, this.held, { x: e.x - this.p0.x, y: e.y - this.p0.y }, this.ctx.place().scale);
    this.p.ontransient({ ...d0, crop: this.rect });
  }

  up(e: PointerIn) {
    if (e.id !== this.pid) return;
    const d0 = this.doc0;
    const rect = this.rect;
    this.stop();
    if (d0 && rect) {
      const next = cropTo(d0, rect);
      if (next !== d0) this.p.ondoc(next);
    }
    this.p.ontransient(null);
  }

  cancel(e: PointerIn) {
    if (e.id !== this.pid) return;
    this.stop();
    this.p.ontransient(null);
  }

  wheel() {}

  cursorAt(q: Point) {
    const h = handleAt(q, frameRect(this.ctx.doc, this.ctx.place()));
    return h ? CURSORS[h] : 'default';
  }

  destroy() {
    this.stop();
  }

  private stop() {
    this.held = null;
    this.pid = -1;
    this.doc0 = null;
    this.rect = null;
  }
}
