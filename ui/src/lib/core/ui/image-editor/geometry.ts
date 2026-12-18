// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The arithmetic of the picture editor, with no page and no canvas: where a
// point of the source lands in the picture that leaves (cropped, then turned),
// how that picture fits the screen, the curve and the arrow drawn through a
// stroke, the box of a text, what two fingers do to a text, and how the crop
// frame follows a handle. The screen and the renderer take all of it from here,
// so a test can hold it without a webview.

import type { Doc, Point, Rect, Size, Turn } from './types';

/** `+ 0` turns a -0 into 0, so a turned zero compares equal to a zero. */
const z = (v: number) => v + 0;
const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

/** An angle brought into (-π, π]. */
function normal(a: number): number {
  let r = a % (2 * Math.PI);
  if (r <= -Math.PI) r += 2 * Math.PI;
  else if (r > Math.PI) r -= 2 * Math.PI;
  return z(r);
}

function rotate(v: Point, angle: number): Point {
  const c = Math.cos(angle);
  const s = Math.sin(angle);
  return { x: v.x * c - v.y * s, y: v.x * s + v.y * c };
}

// ── The picture that leaves ──────────────────────────────────────────────────

/** A point of the source in the picture that leaves: taken from the crop's corner, then turned clockwise with it. */
export function toOut(doc: Doc, p: Point): Point {
  const { x, y, w, h } = doc.crop;
  const qx = p.x - x;
  const qy = p.y - y;
  switch (doc.turn) {
    case 90:
      return { x: z(h - qy), y: z(qx) };
    case 180:
      return { x: z(w - qx), y: z(h - qy) };
    case 270:
      return { x: z(qy), y: z(w - qx) };
    default:
      return { x: z(qx), y: z(qy) };
  }
}

/** A point of the picture that leaves, back in the source: what the screen needs to put a touch into the document. */
export function fromOut(doc: Doc, p: Point): Point {
  const { x, y, w, h } = doc.crop;
  switch (doc.turn) {
    case 90:
      return { x: z(x + p.y), y: z(y + h - p.x) };
    case 180:
      return { x: z(x + w - p.x), y: z(y + h - p.y) };
    case 270:
      return { x: z(x + w - p.y), y: z(y + p.x) };
    default:
      return { x: z(x + p.x), y: z(y + p.y) };
  }
}

/** How the picture that leaves sits on the stage: `screen = out * scale + (x, y)`, (x, y) being its top-left corner. */
export interface Fit {
  scale: number;
  x: number;
  y: number;
}

/** The largest scale at which the picture fits the stage with `pad` around it (never more than 8), centred. */
export function fit(out: Size, stage: Size, pad = 0): Fit {
  const ow = Math.max(out.w, 1);
  const oh = Math.max(out.h, 1);
  const aw = Math.max(stage.w - 2 * pad, 1);
  const ah = Math.max(stage.h - 2 * pad, 1);
  const scale = Math.min(aw / ow, ah / oh, 8);
  return { scale, x: (stage.w - ow * scale) / 2, y: (stage.h - oh * scale) / 2 };
}

// ── Strokes ──────────────────────────────────────────────────────────────────

/** A smooth line through the points of a stroke: `moveTo(start)`, then `quadraticCurveTo(c, to)` for each segment. */
export interface Curve {
  start: Point;
  segments: { c: Point; to: Point }[];
}

/**
 * The line through a stroke by its midpoints: each point is the control of a
 * curve between the midpoints on either side of it, so the line is smooth and
 * still ends on the last point. One point gives no segment (a dot); none gives
 * nothing to draw.
 */
export function curve(points: Point[]): Curve {
  const n = points.length;
  if (n === 0) return { start: { x: 0, y: 0 }, segments: [] };
  const start = points[0];
  if (n === 1) return { start, segments: [] };
  const segments: { c: Point; to: Point }[] = [];
  for (let i = 1; i < n - 2; i++) {
    const a = points[i];
    const b = points[i + 1];
    segments.push({ c: a, to: { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 } });
  }
  segments.push({ c: points[n - 2], to: points[n - 1] });
  return { start, segments };
}

const BARB = (28 * Math.PI) / 180;

/**
 * The head of an arrow: its tip (the last point) and two barbs 4 widths long,
 * 28° off the direction in which the stroke came the last 3 widths of its way.
 * Null for a stroke with no length.
 */
export function arrowHead(points: Point[], width: number): [Point, Point, Point] | null {
  const n = points.length;
  if (n < 2) return null;
  const tip = points[n - 1];
  const reach = 3 * width;
  let walked = 0;
  let base: Point | null = null;
  for (let i = n - 2; i >= 0; i--) {
    walked += Math.hypot(points[i + 1].x - points[i].x, points[i + 1].y - points[i].y);
    const p = points[i];
    // A point back where the tip is (a loop) gives no direction: look further.
    if (walked >= reach && (p.x !== tip.x || p.y !== tip.y)) {
      base = p;
      break;
    }
  }
  if (!base) {
    for (let i = 0; i < n - 1; i++) {
      if (points[i].x !== tip.x || points[i].y !== tip.y) {
        base = points[i];
        break;
      }
    }
  }
  if (!base) return null;
  const dx = tip.x - base.x;
  const dy = tip.y - base.y;
  const len = Math.hypot(dx, dy);
  const back = { x: (-dx / len) * 4 * width, y: (-dy / len) * 4 * width };
  const a = rotate(back, BARB);
  const b = rotate(back, -BARB);
  return [tip, { x: tip.x + a.x, y: tip.y + a.y }, { x: tip.x + b.x, y: tip.y + b.y }];
}

// ── Texts ────────────────────────────────────────────────────────────────────

/** The corners of a box of `box` at `scale`, centred on `at` and turned by `angle` clockwise: top-left, top-right, bottom-right, bottom-left. */
export function corners(at: Point, box: Size, scale: number, angle: number): [Point, Point, Point, Point] {
  const hw = (box.w * scale) / 2;
  const hh = (box.h * scale) / 2;
  const local: [Point, Point, Point, Point] = [
    { x: -hw, y: -hh },
    { x: hw, y: -hh },
    { x: hw, y: hh },
    { x: -hw, y: hh },
  ];
  return local.map((c) => {
    const r = rotate(c, angle);
    return { x: at.x + r.x, y: at.y + r.y };
  }) as [Point, Point, Point, Point];
}

/** Whether `p` falls on the turned box, grown by `slop` on every side so a finger finds a thin line of text. */
export function inBox(p: Point, at: Point, box: Size, scale: number, angle: number, slop = 0): boolean {
  const l = rotate({ x: p.x - at.x, y: p.y - at.y }, -angle);
  return Math.abs(l.x) <= (box.w * scale) / 2 + slop && Math.abs(l.y) <= (box.h * scale) / 2 + slop;
}

// ── Two fingers ──────────────────────────────────────────────────────────────

/** What two fingers did: how much they spread and turned, and where their middle went from and to. */
export interface Pinch {
  scale: number;
  angle: number;
  from: Point;
  to: Point;
}

/** The scale and the turn that carry the pair (a0, b0) to (a1, b1); fingers on one spot neither scale nor turn. */
export function pinch(a0: Point, b0: Point, a1: Point, b1: Point): Pinch {
  const v0 = { x: b0.x - a0.x, y: b0.y - a0.y };
  const v1 = { x: b1.x - a1.x, y: b1.y - a1.y };
  const l0 = Math.hypot(v0.x, v0.y);
  const l1 = Math.hypot(v1.x, v1.y);
  return {
    scale: l0 > 0 ? l1 / l0 : 1,
    angle: l0 > 0 && l1 > 0 ? normal(Math.atan2(v1.y, v1.x) - Math.atan2(v0.y, v0.x)) : 0,
    from: { x: (a0.x + b0.x) / 2, y: (a0.y + b0.y) / 2 },
    to: { x: (a1.x + b1.x) / 2, y: (a1.y + b1.y) / 2 },
  };
}

/**
 * Where a text goes under the gesture: scaled and turned about the fingers'
 * first middle, then moved to their middle now. The scale stops at the limits
 * and the text's place follows the scale it got, so it stays under the fingers.
 */
export function pinched(
  item: { at: Point; scale: number; angle: number },
  g: Pinch,
  limits: { min: number; max: number } = { min: 0.2, max: 12 },
): { at: Point; scale: number; angle: number } {
  const scale = clamp(item.scale * g.scale, limits.min, limits.max);
  const k = item.scale > 0 ? scale / item.scale : g.scale;
  const r = rotate({ x: item.at.x - g.from.x, y: item.at.y - g.from.y }, g.angle);
  return {
    at: { x: g.to.x + r.x * k, y: g.to.y + r.y * k },
    scale,
    angle: normal(item.angle + g.angle),
  };
}

/** An angle near a multiple of `step` (by `within` radians or less) becomes that multiple, so a text lies level easily. */
export function snapAngle(angle: number, step = Math.PI / 2, within = 0.06): number {
  const m = Math.round(angle / step) * step;
  return Math.abs(angle - m) <= within ? z(m) : angle;
}

// ── The crop frame ───────────────────────────────────────────────────────────

/** What is held of the crop frame: a side, a corner, or the whole frame. */
export type CropHandle = 'n' | 's' | 'e' | 'w' | 'ne' | 'nw' | 'se' | 'sw' | 'move';

/**
 * A rectangle brought inside `bounds` with sides of at least `min` (the side
 * of the bounds when that is less). What lies outside is cut off; a side too
 * short grows from its left or top edge, and back inside when it would leave.
 */
export function keptInside(rect: Rect, bounds: Size, min: number): Rect {
  const side = (a: number, b: number, size: number): [number, number] => {
    let lo = clamp(Math.min(a, b), 0, size);
    let hi = clamp(Math.max(a, b), 0, size);
    const least = Math.min(min, size);
    if (hi - lo < least) {
      hi = lo + least;
      if (hi > size) {
        hi = size;
        lo = size - least;
      }
    }
    return [lo, hi];
  };
  const [l, r] = side(rect.x, rect.x + rect.w, bounds.w);
  const [t, b] = side(rect.y, rect.y + rect.h, bounds.h);
  return { x: z(l), y: z(t), w: r - l, h: b - t };
}

/**
 * The crop frame after its `handle` went `d` (source pixels): the sides held
 * move and the opposite ones stay, each stopping at the bounds and at `min`
 * from the other; the whole frame moves without leaving the bounds.
 */
export function dragCrop(rect: Rect, handle: CropHandle, d: Point, bounds: Size, min: number): Rect {
  const f = keptInside(rect, bounds, min);
  const mw = Math.min(min, bounds.w);
  const mh = Math.min(min, bounds.h);
  if (handle === 'move') {
    return { x: z(clamp(f.x + d.x, 0, bounds.w - f.w)), y: z(clamp(f.y + d.y, 0, bounds.h - f.h)), w: f.w, h: f.h };
  }
  let l = f.x;
  let t = f.y;
  let r = f.x + f.w;
  let b = f.y + f.h;
  if (handle.includes('w')) l = clamp(l + d.x, 0, r - mw);
  if (handle.includes('e')) r = clamp(r + d.x, l + mw, bounds.w);
  if (handle.includes('n')) t = clamp(t + d.y, 0, b - mh);
  if (handle.includes('s')) b = clamp(b + d.y, t + mh, bounds.h);
  return { x: z(l), y: z(t), w: r - l, h: b - t };
}

/**
 * A shift of the source as it shows on the turned picture, or (`back`) a shift
 * seen on the turned picture as it is in the source: a finger dragging the
 * frame on the screen moves it in the source by this.
 */
export function turnedVector(v: Point, turn: Turn, back = false): Point {
  const q = back ? ((360 - turn) % 360) as Turn : turn;
  switch (q) {
    case 90:
      return { x: z(-v.y), y: z(v.x) };
    case 180:
      return { x: z(-v.x), y: z(-v.y) };
    case 270:
      return { x: z(v.y), y: z(-v.x) };
    default:
      return { x: z(v.x), y: z(v.y) };
  }
}

const SIDES = ['n', 'e', 's', 'w'] as const;

/** The handle of the source frame that shows as `handle` on the picture turned by `turn`. */
export function turnedHandle(handle: CropHandle, turn: Turn): CropHandle {
  if (handle === 'move' || turn === 0) return handle;
  const steps = turn / 90;
  const letters = [...handle].map((c) => SIDES[(SIDES.indexOf(c as (typeof SIDES)[number]) - steps + 4) % 4]);
  const ns = letters.find((c) => c === 'n' || c === 's') ?? '';
  const ew = letters.find((c) => c === 'e' || c === 'w') ?? '';
  return (ns + ew) as CropHandle;
}
