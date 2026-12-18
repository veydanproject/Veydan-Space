// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The hand of «Текст»: the pointers go through textGestures.ts; texts are
// added, selected, dragged, scaled and turned. A gesture on a text shows a
// document of its own while it runs (`ontransient`) and gives one step when
// it ends (`ondoc`). A text's centre never leaves the kept part.

import { keptAt } from './crop';
import { corners, inBox, pinched, snapAngle, type Pinch } from './geometry';
import type { PointerIn, WheelIn } from './gestures';
import { raiseItem, replaceItem } from './model';
import type { Hand, Place, StageCtx } from './stage';
import type { TextKit } from './text';
import { TextGestures, type TextAction, type TextWorld } from './textGestures';
import { TEXT_SCREEN_PX } from './tools';
import type { Doc, Point, TextItem } from './types';

export interface TextProps {
  kit: TextKit;
  selected: number | null;
  /** The text whose words are being typed: left out of the picture. */
  hidden: number | null;
  onselect: (id: number | null) => void;
  /**
   * A tap on an empty spot of the picture: a new text there, `size` and `angle` making it level and about 32 px tall on
   * the screen. `room` (here and in `onedit`) is how wide a line typed at 32 px may be for the text to fit across the picture.
   */
  onadd: (at: Point, size: number, angle: number, room: number) => void;
  onedit: (id: number, room: number) => void;
  ontransient: (doc: Doc | null) => void;
  /** A gesture ended: its document is one step. */
  ondoc: (doc: Doc) => void;
}

/** How far beside a text a finger still takes it, in CSS pixels. */
const SLOP = 8;
/** How long the wheel must rest before its scaling of a text is one step. */
const WHEEL_REST_MS = 300;

export const textOf = (d: Doc, id: number | null) =>
  id === null ? null : (d.items.find((i): i is TextItem => i.kind === 'text' && i.id === id) ?? null);

export class TextHand implements Hand {
  private tg = new TextGestures();
  /** The document a gesture on a text started from (the text raised to the front), and the text as its current move began. */
  private base: Doc | null = null;
  private from: TextItem | null = null;
  private moved: Doc | null = null;
  private wheelTimer: ReturnType<typeof setTimeout> | undefined;
  private world: TextWorld;

  constructor(
    private ctx: StageCtx,
    private p: TextProps,
  ) {
    const hit = (q: Point) => this.hit(q);
    this.world = { hit, inside: (q) => ctx.inside(q), get selected() { return p.selected; } };
  }

  get busy() {
    return this.tg.busy;
  }

  get space() {
    return this.tg.space;
  }

  set space(v: boolean) {
    this.tg.space = v;
  }

  down(e: PointerIn) {
    this.run(this.tg.pointerDown(e, this.world));
  }

  /** A finger on the frame's handle of the selected text. */
  handleDown(e: PointerIn) {
    if (this.p.selected !== null) this.run(this.tg.handleDown(e, this.p.selected));
  }

  move(e: PointerIn) {
    this.run(this.tg.pointerMove(e));
  }

  up(e: PointerIn) {
    this.run(this.tg.pointerUp(e, this.world));
  }

  cancel(e: PointerIn) {
    this.run(this.tg.pointerCancel(e));
  }

  wheel(w: WheelIn) {
    this.run(this.tg.wheel(w, this.world));
  }

  cursorAt(q: Point) {
    return this.hit(q) !== null ? 'move' : 'text';
  }

  destroy() {
    clearTimeout(this.wheelTimer);
  }

  /** The top-most text under a point of the stage, a little round each text counted in. */
  hit(q: Point): number | null {
    const { ctx, p } = this;
    const pl = ctx.place();
    const s = ctx.toSource(q, pl);
    const slop = SLOP / pl.scale;
    const items = ctx.doc.items;
    for (let i = items.length - 1; i >= 0; i--) {
      const it = items[i];
      if (it.kind !== 'text' || it.id === p.hidden) continue;
      if (inBox(s, it.at, p.kit.layout(it).box, it.scale, it.angle, slop)) return it.id;
    }
    return null;
  }

  /** The frame of the selected text on the stage, a little larger than the letters; null when there is none to show. */
  frameCorners(): [Point, Point, Point, Point] | null {
    const { ctx, p } = this;
    if (p.selected === null || p.selected === p.hidden) return null;
    const it = textOf(ctx.doc, p.selected);
    if (!it) return null;
    const pl = ctx.place();
    const box = p.kit.layout(it).box;
    const grow = 12 / (pl.scale * it.scale);
    const cs = corners(it.at, { w: box.w + grow, h: box.h + grow }, it.scale, it.angle);
    return cs.map((c) => ctx.toStage(c, pl)) as [Point, Point, Point, Point];
  }

  /** The keys on the frame's handle: one step each. */
  nudge(factor: number, angle: number) {
    const it = textOf(this.ctx.doc, this.p.selected);
    if (it) this.p.ondoc(replaceItem(this.ctx.doc, { ...it, ...pinched(it, { scale: factor, angle, from: it.at, to: it.at }) }));
  }

  private begin(id: number): TextItem | null {
    if (!this.base) {
      this.base = raiseItem(this.ctx.doc, id);
      this.p.onselect(id);
    }
    this.from = textOf(this.moved ?? this.base, id);
    return this.from;
  }

  private show(item: TextItem) {
    if (!this.base) return;
    this.moved = replaceItem(this.base, { ...item, at: keptAt(item.at, this.base.crop) });
    this.p.ontransient(this.moved);
  }

  private finish(keep: boolean) {
    clearTimeout(this.wheelTimer);
    if (keep && this.moved) this.p.ondoc(this.moved);
    this.base = null;
    this.from = null;
    this.moved = null;
    this.p.ontransient(null);
  }

  /** The text carried by a gesture of the stage: the points of `g` taken into the source. */
  private carried(item: TextItem, g: Pinch, pl: Place): TextItem {
    const r = pinched(item, { ...g, from: this.ctx.toSource(g.from, pl), to: this.ctx.toSource(g.to, pl) });
    return { ...item, ...r, angle: snapAngle(r.angle) };
  }

  private run(actions: TextAction[]) {
    const { ctx, p } = this;
    for (const a of actions) {
      switch (a.type) {
        case 'capture':
          ctx.capture(a.id);
          break;
        case 'select':
          p.onselect(a.id);
          break;
        case 'add': {
          const pl = ctx.place();
          // Level on the screen whatever the turn of the picture.
          const turn = (-ctx.doc.turn * Math.PI) / 180;
          p.onadd(ctx.toSource(a.at, pl), TEXT_SCREEN_PX / pl.scale, turn <= -Math.PI ? turn + 2 * Math.PI : turn, ctx.roomFor(TEXT_SCREEN_PX, pl));
          break;
        }
        case 'edit': {
          const it = textOf(ctx.doc, a.id);
          const pl = ctx.place();
          p.onedit(a.id, it ? ctx.roomFor(it.size * it.scale * pl.scale, pl) : Infinity);
          break;
        }
        case 'drag': {
          const it = this.from ?? this.begin(a.id);
          if (!it) break;
          const pl = ctx.place();
          const s0 = ctx.toSource(a.from, pl);
          const s1 = ctx.toSource(a.to, pl);
          this.show({ ...it, at: { x: it.at.x + s1.x - s0.x, y: it.at.y + s1.y - s0.y } });
          break;
        }
        case 'pinch-start':
          this.begin(a.id);
          break;
        case 'pinch':
          if (this.from) this.show(this.carried(this.from, a.g, ctx.place()));
          break;
        case 'handle': {
          const it = this.from ?? this.begin(a.id);
          if (!it) break;
          const pl = ctx.place();
          const c = ctx.toStage(it.at, pl);
          const d0 = { x: a.from.x - c.x, y: a.from.y - c.y };
          const d1 = { x: a.to.x - c.x, y: a.to.y - c.y };
          const l0 = Math.hypot(d0.x, d0.y);
          if (l0 === 0) break;
          const turn = Math.atan2(d1.y, d1.x) - Math.atan2(d0.y, d0.x);
          const r = pinched(it, { scale: Math.hypot(d1.x, d1.y) / l0, angle: turn, from: it.at, to: it.at });
          this.show({ ...it, ...r, angle: snapAngle(r.angle) });
          break;
        }
        case 'scale': {
          // The wheel: each turn scales what is shown; the steps rest into one.
          if (!this.base) this.begin(a.id);
          const it = textOf(this.moved ?? this.base!, a.id);
          if (!it) break;
          this.show({ ...it, ...pinched(it, { scale: a.factor, angle: 0, from: it.at, to: it.at }) });
          clearTimeout(this.wheelTimer);
          this.wheelTimer = setTimeout(() => this.finish(true), WHEEL_REST_MS);
          break;
        }
        case 'end':
          this.finish(true);
          break;
        case 'cancel':
          this.finish(false);
          break;
        default:
          ctx.view(a);
      }
    }
  }
}
