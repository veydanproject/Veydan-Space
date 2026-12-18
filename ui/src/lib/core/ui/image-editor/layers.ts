// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The canvases of an open picture, all at its working size: the photo, the
// photo blurred (made on the first blur), the paint of the strokes made, the
// paint with the stroke under the finger, and a scratch for the inks that
// need one. The screen draws from them; «Готово» draws the file from them.

import { outPixels, outScale, type OutType } from './export';
import { drawOut, paintPlan, paintStroke, type PaintEnv } from './paint';
import type { TextKit } from './text';
import { outSize } from './model';
import type { Doc, Item, Size, Stroke } from './types';

/** A plain canvas of the page (no OffscreenCanvas: iOS 16.0–16.3 has none). */
export function newCanvas(w: number, h: number): HTMLCanvasElement {
  const c = document.createElement('canvas');
  c.width = w;
  c.height = h;
  return c;
}

function ctx2d(c: HTMLCanvasElement): CanvasRenderingContext2D {
  const ctx = c.getContext('2d');
  if (!ctx) throw new Error('imged.no_canvas');
  return ctx;
}

/** WebKit frees a canvas's memory late unless it is made empty. */
export function freeCanvas(c: HTMLCanvasElement | null): void {
  if (!c) return;
  c.width = 0;
  c.height = 0;
}

/** How far the photo is drawn down for the blur: about 64 px on its long side, a twelfth at least. */
export const blurDivisor = (size: Size) => Math.max(12, Math.round(Math.max(size.w, size.h) / 64));

/**
 * The photo smeared beyond reading: drawn down to about 64 px and back up, a
 * step at a time, so it comes out soft rather than in blocks (`ctx.filter`
 * would be simpler, and WebKit ignores it). Small print must not survive it.
 */
function blurredOf(photo: HTMLCanvasElement): HTMLCanvasElement {
  const { width: w, height: h } = photo;
  const steps = [4, blurDivisor({ w, h })].map((k) => ({ w: Math.max(1, Math.round(w / k)), h: Math.max(1, Math.round(h / k)) }));
  const draw = (from: HTMLCanvasElement, to: Size) => {
    const c = newCanvas(to.w, to.h);
    const x = ctx2d(c);
    x.imageSmoothingEnabled = true;
    x.imageSmoothingQuality = 'high';
    x.drawImage(from, 0, 0, to.w, to.h);
    return c;
  };
  const quarter = draw(photo, steps[0]);
  const twelfth = draw(quarter, steps[1]);
  const back = draw(twelfth, steps[0]);
  const full = draw(back, { w, h });
  for (const c of [quarter, twelfth, back]) freeCanvas(c);
  return full;
}

export class Layers {
  readonly size: Size;
  readonly photo: HTMLCanvasElement;
  private readonly paint: HTMLCanvasElement;
  private readonly work: HTMLCanvasElement;
  private scratchC: HTMLCanvasElement | null = null;
  private blurredC: HTMLCanvasElement | null = null;
  /** The items whose strokes the paint layer holds. */
  private painted: readonly Item[] = [];
  /** The stroke under the finger; shown over the paint until it is made. */
  live: Stroke | null = null;
  private readonly env: PaintEnv;

  constructor(photo: HTMLCanvasElement) {
    this.photo = photo;
    this.size = { w: photo.width, h: photo.height };
    this.paint = newCanvas(photo.width, photo.height);
    this.work = newCanvas(photo.width, photo.height);
    this.env = {
      scratch: () => ctx2d((this.scratchC ??= newCanvas(this.size.w, this.size.h))),
      blurred: () => (this.blurredC ??= blurredOf(this.photo)),
    };
  }

  /** Brings the paint layer to the strokes of `items`; true when it changed. */
  sync(items: readonly Item[]): boolean {
    if (items === this.painted) return false;
    const plan = paintPlan(this.painted, items);
    this.painted = items;
    if (!plan.repaint && plan.add.length === 0) return false;
    const ctx = ctx2d(this.paint);
    if (plan.repaint) ctx.clearRect(0, 0, this.size.w, this.size.h);
    for (const s of plan.add) paintStroke(ctx, s, this.env);
    return true;
  }

  /** The paint to show: with the stroke under the finger when there is one (painted anew each frame). */
  shown(): HTMLCanvasElement {
    if (!this.live) return this.paint;
    const ctx = ctx2d(this.work);
    ctx.clearRect(0, 0, this.size.w, this.size.h);
    ctx.drawImage(this.paint, 0, 0);
    paintStroke(ctx, this.live, this.env, false);
    return this.work;
  }

  /** The picture as it leaves, with its texts, on a canvas of its own (the caller frees it); a JPEG gets a white ground under it. */
  exportCanvas(doc: Doc, type: OutType, kit: TextKit): HTMLCanvasElement {
    this.sync(doc.items);
    const out = outSize(doc);
    const scale = outScale(out);
    const px = outPixels(out, scale);
    const c = newCanvas(px.w, px.h);
    const ctx = ctx2d(c);
    if (type === 'image/jpeg') {
      ctx.fillStyle = '#fff';
      ctx.fillRect(0, 0, px.w, px.h);
    }
    drawOut(ctx, doc, this.photo, this.paint, px.w / out.w, { kit });
    return c;
  }

  destroy(): void {
    for (const c of [this.photo, this.paint, this.work, this.scratchC, this.blurredC]) freeCanvas(c);
    this.scratchC = null;
    this.blurredC = null;
    this.live = null;
  }
}
