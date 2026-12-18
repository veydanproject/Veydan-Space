// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The hand of «Рисунок»: the pointers go through gestures.ts; a stroke is
// drawn live over the paint and made into the document when the finger lifts.

import { Gestures, type Action, type PointerIn, type WheelIn } from './gestures';
import type { Layers } from './layers';
import { nextId, thinned } from './model';
import type { Hand, StageCtx } from './stage';
import { INK_WIDTH } from './tools';
import type { Ink, Stroke } from './types';

export interface DrawProps {
  layers: Layers;
  ink: Ink;
  color: string;
  /** The width chosen, in CSS pixels of the screen. */
  width: number;
  oncommit: (stroke: Stroke) => void;
}

export class DrawHand implements Hand {
  private g = new Gestures();

  constructor(
    private ctx: StageCtx,
    private p: DrawProps,
  ) {}

  get busy() {
    return this.g.drawing;
  }

  get space() {
    return this.g.space;
  }

  set space(v: boolean) {
    this.g.space = v;
  }

  down(e: PointerIn) {
    this.run(this.g.pointerDown(e));
  }

  move(e: PointerIn, points: PointerIn[]) {
    this.run(this.g.pointerMove(e, points));
  }

  up(e: PointerIn) {
    this.run(this.g.pointerUp(e));
  }

  cancel(e: PointerIn) {
    this.run(this.g.pointerCancel(e));
  }

  wheel(w: WheelIn) {
    this.run(this.g.wheel(w));
  }

  cursorAt() {
    return 'crosshair';
  }

  destroy() {}

  private run(actions: Action[]) {
    const { ctx, p } = this;
    const layers = p.layers;
    for (const a of actions) {
      switch (a.type) {
        case 'capture':
          ctx.capture(a.id);
          break;
        case 'stroke-start': {
          const pl = ctx.place();
          layers.live = { kind: 'stroke', id: 0, ink: p.ink, color: p.color, width: (p.width * INK_WIDTH[p.ink]) / pl.scale, points: [ctx.toSource(a.at, pl)] };
          ctx.invalidate();
          break;
        }
        case 'stroke-move': {
          const live = layers.live;
          if (!live) break;
          const pl = ctx.place();
          // About a pixel of the screen apart: closer points add weight and nothing to see.
          layers.live = { ...live, points: thinned([...live.points, ...a.points.map((q) => ctx.toSource(q, pl))], 1 / pl.scale) };
          ctx.invalidate();
          break;
        }
        case 'stroke-end': {
          const live = layers.live;
          layers.live = null;
          if (live) p.oncommit({ ...live, id: nextId(ctx.doc) });
          ctx.invalidate();
          break;
        }
        case 'stroke-cancel':
          layers.live = null;
          ctx.invalidate();
          break;
        default:
          ctx.view(a);
      }
    }
  }
}
