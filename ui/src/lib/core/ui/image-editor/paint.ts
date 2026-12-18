// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// How the picture editor paints: a stroke of each ink into a layer, which
// strokes a layer still lacks, and the picture that leaves drawn from the
// photo and its paint. The same functions draw the screen, the stroke under
// the finger and the file on «Готово», so what is seen is what is sent.
//
// Only Canvas 2D that every webview has: no `filter` (WebKit ignores it), no
// OffscreenCanvas (iOS 16.0–16.3 has none), no Path2D (a test cannot record it).

import { getStroke } from 'perfect-freehand';
import { arrowHead, curve } from './geometry';
import { drawText, type TextKit } from './text';
import type { Doc, Item, Point, Stroke } from './types';

type Ctx = CanvasRenderingContext2D;

/** How much of its colour a marker leaves: the picture shows through. */
export const MARKER_ALPHA = 0.45;

/** What painting a stroke needs besides its layer. */
export interface PaintEnv {
  /** A scratch layer of the layer's size; the painter clears the part it uses. */
  scratch(): Ctx;
  /** The photo blurred, at the layer's size (made the first time a blur asks). */
  blurred(): CanvasImageSource;
}

// ── Which strokes a layer lacks ──────────────────────────────────────────────

/** What the paint layer must do to show `next`: paint `add` over what it has, after clearing it all when `repaint`. */
export interface PaintPlan {
  repaint: boolean;
  add: Stroke[];
}

const strokes = (items: readonly Item[]) => items.filter((i): i is Stroke => i.kind === 'stroke');

/**
 * Compares the strokes the layer holds with those of the document, by the
 * objects themselves (an id may come back after an undo): strokes only added
 * at the end are painted alone, anything else repaints the layer from empty.
 * Texts are not paint and change nothing here.
 */
export function paintPlan(prev: readonly Item[], next: readonly Item[]): PaintPlan {
  const was = strokes(prev);
  const now = strokes(next);
  if (was.length <= now.length && was.every((s, i) => s === now[i])) return { repaint: false, add: now.slice(was.length) };
  return { repaint: true, add: now };
}

// ── A stroke ─────────────────────────────────────────────────────────────────

/** The part of the layer a stroke can touch, in whole pixels, inside the layer. */
export function strokeBounds(points: Point[], width: number, size: { w: number; h: number }) {
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (const p of points) {
    if (p.x < x0) x0 = p.x;
    if (p.y < y0) y0 = p.y;
    if (p.x > x1) x1 = p.x;
    if (p.y > y1) y1 = p.y;
  }
  // An arrow's barbs reach 4 widths out; the rest stay within half a width.
  const m = width * 4 + 2;
  const x = Math.max(0, Math.floor(x0 - m));
  const y = Math.max(0, Math.floor(y0 - m));
  return { x, y, w: Math.max(0, Math.min(size.w, Math.ceil(x1 + m)) - x), h: Math.max(0, Math.min(size.h, Math.ceil(y1 + m)) - y) };
}

/** A line of even width through the points (a dot for one), in the context's current colour. */
function line(ctx: Ctx, points: Point[], width: number): void {
  ctx.lineWidth = width;
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';
  ctx.beginPath();
  if (points.length === 1) {
    ctx.arc(points[0].x, points[0].y, width / 2, 0, Math.PI * 2);
    ctx.fill();
    return;
  }
  const c = curve(points);
  ctx.moveTo(c.start.x, c.start.y);
  for (const s of c.segments) ctx.quadraticCurveTo(s.c.x, s.c.y, s.to.x, s.to.y);
  ctx.stroke();
}

/** A pen's line: the outline of perfect-freehand, thicker where the stylus pressed harder. */
function pen(ctx: Ctx, stroke: Stroke, last: boolean): void {
  const pressed = stroke.points.some((p) => p.p !== undefined);
  const outline = getStroke(
    stroke.points.map((p) => ({ x: p.x, y: p.y, pressure: p.p ?? 0.5 })),
    { size: stroke.width, thinning: pressed ? 0.5 : 0.35, smoothing: 0.5, streamline: 0.35, simulatePressure: !pressed, last },
  );
  ctx.beginPath();
  if (outline.length < 3) {
    const p = stroke.points[0];
    ctx.arc(p.x, p.y, stroke.width / 2, 0, Math.PI * 2);
  } else {
    ctx.moveTo(outline[0][0], outline[0][1]);
    for (let i = 1; i < outline.length; i++) ctx.lineTo(outline[i][0], outline[i][1]);
    ctx.closePath();
  }
  ctx.fill();
}

/** An arrow: a line, and its head as a triangle rounded by a line of the same width round it. */
function arrow(ctx: Ctx, stroke: Stroke): void {
  line(ctx, stroke.points, stroke.width);
  const head = arrowHead(stroke.points, stroke.width);
  if (!head) return;
  ctx.beginPath();
  ctx.moveTo(head[0].x, head[0].y);
  ctx.lineTo(head[1].x, head[1].y);
  ctx.lineTo(head[2].x, head[2].y);
  ctx.closePath();
  ctx.fill();
  ctx.stroke();
}

/**
 * Paints one stroke into a layer. A marker is painted whole on the scratch
 * and laid on with its alpha, so it does not darken where it crosses itself; a
 * blur takes the blurred photo through the stroke's shape; an eraser takes
 * paint away and leaves the photo. `last` is false while the finger is down.
 */
export function paintStroke(ctx: Ctx, stroke: Stroke, env: PaintEnv, last = true): void {
  if (stroke.points.length === 0) return;
  ctx.save();
  ctx.fillStyle = stroke.color;
  ctx.strokeStyle = stroke.color;
  switch (stroke.ink) {
    case 'pen':
      pen(ctx, stroke, last);
      break;
    case 'arrow':
      arrow(ctx, stroke);
      break;
    case 'eraser':
      ctx.fillStyle = '#000';
      ctx.strokeStyle = '#000';
      ctx.globalCompositeOperation = 'destination-out';
      line(ctx, stroke.points, stroke.width);
      break;
    case 'marker':
    case 'blur': {
      const b = strokeBounds(stroke.points, stroke.width, { w: ctx.canvas.width, h: ctx.canvas.height });
      if (b.w === 0 || b.h === 0) break;
      const s = env.scratch();
      s.save();
      s.clearRect(b.x, b.y, b.w, b.h);
      s.fillStyle = stroke.ink === 'marker' ? stroke.color : '#000';
      s.strokeStyle = s.fillStyle;
      line(s, stroke.points, stroke.width);
      if (stroke.ink === 'blur') {
        s.globalCompositeOperation = 'source-in';
        s.drawImage(env.blurred(), b.x, b.y, b.w, b.h, b.x, b.y, b.w, b.h);
      }
      s.restore();
      if (stroke.ink === 'marker') ctx.globalAlpha = MARKER_ALPHA;
      ctx.drawImage(s.canvas, b.x, b.y, b.w, b.h, b.x, b.y, b.w, b.h);
      break;
    }
  }
  ctx.restore();
}

// ── The picture that leaves ──────────────────────────────────────────────────

/** The transform of the quarter turn, as `toOut` turns: `[a, b, c, d, e, f]` of `ctx.transform`. */
export function turnMatrix(doc: Doc): [number, number, number, number, number, number] {
  const { w, h } = doc.crop;
  switch (doc.turn) {
    case 90:
      return [0, 1, -1, 0, h, 0];
    case 180:
      return [-1, 0, 0, -1, w, h];
    case 270:
      return [0, -1, 1, 0, 0, w];
    default:
      return [1, 0, 0, 1, 0, 0];
  }
}

/** The texts to draw over the paint: the font they take, and one left out (the one being typed, shown in its own field). */
export interface DrawTexts {
  kit: TextKit;
  skip?: number | null;
}

/**
 * Draws the picture as it leaves, at `scale` pixels per source pixel, with
 * its top-left at the context's origin: the photo, its paint, then the texts
 * in their order over all the paint, cropped and turned. The screen calls it
 * under its view, the export into the file.
 */
export function drawOut(ctx: Ctx, doc: Doc, photo: CanvasImageSource, paint: CanvasImageSource, scale: number, texts?: DrawTexts): void {
  const { x, y, w, h } = doc.crop;
  ctx.save();
  ctx.scale(scale, scale);
  ctx.transform(...turnMatrix(doc));
  ctx.translate(-x, -y);
  ctx.beginPath();
  ctx.rect(x, y, w, h);
  ctx.clip();
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = 'high';
  ctx.drawImage(photo, 0, 0);
  ctx.drawImage(paint, 0, 0);
  if (texts) {
    for (const it of doc.items) {
      if (it.kind === 'text' && it.id !== texts.skip) drawText(ctx, it, texts.kit.layout(it), texts.kit.family);
    }
  }
  ctx.restore();
}
