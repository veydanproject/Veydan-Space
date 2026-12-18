// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The texts of the picture editor: how words are broken into the lines the
// user saw while typing, the box a text takes, which of white and near-black
// reads on a colour, and the text drawn. The canvas draws exactly the lines
// of the document: the soft wraps of the typing became real line breaks.

import { addItem, nextId, removeItem, replaceItem } from './model';
import type { Doc, Point, Size, TextItem, TextStyle } from './types';

type Ctx = CanvasRenderingContext2D;

/** The height of a line, in sizes of the letters. */
export const LINE_HEIGHT = 1.25;
/** The room a plate leaves round the letters, in sizes of the letters. */
export const PLATE_PAD_X = 0.45;
export const PLATE_PAD_Y = 0.2;
/** The width of the line round outlined letters, in sizes of the letters. */
export const OUTLINE = 1 / 7;

/** What the editor needs to lay texts out: the app's font, a ruler for it, and the layout of a text (kept per item). */
export interface TextKit {
  family: string;
  /** The width of `s` in the font at `px` pixels. */
  measure(s: string, px: number): number;
  layout(item: TextItem): TextLayout;
}

export interface TextLayout {
  lines: string[];
  /** The box of the text at scale 1, in pixels of the source: the letters, and the plate or the line round them. */
  box: Size;
}

/** A text whose words are being typed: a new one (`id` null) at a spot, or one of the document. */
export interface Typing {
  id: number | null;
  at: Point;
  size: number;
  angle: number;
  color: string;
  style: TextStyle;
  text: string;
}

/**
 * The document once the typing is done, and the text to select. Words: a new
 * text, or the old one with its words, colour and style changed. No words: no
 * new text, and an old one goes.
 */
export function typed(doc: Doc, t: Typing, words: string): { doc: Doc; id: number | null } {
  const old = t.id === null ? null : doc.items.find((i): i is TextItem => i.kind === 'text' && i.id === t.id) ?? null;
  if (words.trim() === '') return { doc: old ? removeItem(doc, old.id) : doc, id: null };
  if (old) {
    if (old.text === words && old.color === t.color && old.style === t.style) return { doc, id: old.id };
    return { doc: replaceItem(doc, { ...old, text: words, color: t.color, style: t.style }), id: old.id };
  }
  const id = nextId(doc);
  const item: TextItem = { kind: 'text', id, text: words, color: t.color, style: t.style, at: t.at, size: t.size, scale: 1, angle: t.angle };
  return { doc: addItem(doc, item), id };
}

/** The font of a text at `px` pixels. */
export const fontOf = (px: number, family: string) => `600 ${px}px ${family}`;

/** The characters of a word as a reader sees them (an emoji of several code points stays whole). */
function graphemes(s: string): string[] {
  const Seg = (Intl as unknown as { Segmenter?: new (l?: string, o?: { granularity: string }) => { segment(s: string): Iterable<{ segment: string }> } }).Segmenter;
  if (Seg) return Array.from(new Seg(undefined, { granularity: 'grapheme' }).segment(s), (x) => x.segment);
  return Array.from(s);
}

/**
 * The lines of `text` no wider than `maxWidth`: broken between words, a word
 * longer than a line cut where it no longer fits (so are Chinese or Japanese,
 * which have no spaces), the user's own line breaks kept.
 */
export function wrapLines(text: string, maxWidth: number, measure: (s: string) => number): string[] {
  const out: string[] = [];
  for (const para of text.split('\n')) {
    let line = '';
    for (const token of para.match(/\s+|\S+/g) ?? []) {
      if (measure((line + token).trimEnd()) <= maxWidth) {
        line += token;
        continue;
      }
      if (/^\s+$/.test(token)) {
        // A space that does not fit ends the line; the next starts with a word.
        out.push(line.trimEnd());
        line = '';
        continue;
      }
      if (line.trim() !== '') out.push(line.trimEnd());
      line = '';
      if (measure(token) <= maxWidth) {
        line = token;
        continue;
      }
      for (const ch of graphemes(token)) {
        if (line !== '' && measure(line + ch) > maxWidth) {
          out.push(line);
          line = ch;
        } else line += ch;
      }
    }
    out.push(line.trimEnd());
  }
  return out;
}

/** The lines of a text and its box, `measure` being the width of a string at a size in pixels. */
export function layout(item: TextItem, measure: (s: string, px: number) => number): TextLayout {
  const lines = item.text.split('\n');
  const w = Math.max(0, ...lines.map((l) => measure(l, item.size)));
  const h = lines.length * LINE_HEIGHT * item.size;
  if (item.style === 'plate') return { lines, box: { w: w + 2 * PLATE_PAD_X * item.size, h: h + 2 * PLATE_PAD_Y * item.size } };
  if (item.style === 'outline') return { lines, box: { w: w + OUTLINE * item.size, h: h + OUTLINE * item.size } };
  return { lines, box: { w, h } };
}

/** The red, green and blue of a CSS colour written `#rgb`, `#rrggbb` or `rgb(…)`; null for anything else. */
function rgb(color: string): [number, number, number] | null {
  const c = color.trim().toLowerCase();
  let m = /^#([0-9a-f])([0-9a-f])([0-9a-f])$/.exec(c);
  if (m) return [m[1], m[2], m[3]].map((h) => parseInt(h + h, 16)) as [number, number, number];
  m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/.exec(c);
  if (m) return [m[1], m[2], m[3]].map((h) => parseInt(h, 16)) as [number, number, number];
  m = /^rgba?\(\s*(\d+)[\s,]+(\d+)[\s,]+(\d+)/.exec(c);
  if (m) return [Number(m[1]), Number(m[2]), Number(m[3])];
  return null;
}

/** The relative luminance of a colour (WCAG), 0 for black to 1 for white; an unknown colour counts as dark. */
export function luminance(color: string): number {
  const v = rgb(color);
  if (!v) return 0;
  const [r, g, b] = v.map((x) => {
    const s = x / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/**
 * White or near-black, whichever reads on `color`. The turn is at a luminance
 * of 0.4 rather than where the contrast of the two is equal (about 0.18): so
 * red, blue and purple take white letters, as they do everywhere else, and
 * keep a contrast of 3:1 or more, enough for letters this large.
 */
export function readableOn(color: string): '#ffffff' | '#111111' {
  return luminance(color) > 0.4 ? '#111111' : '#ffffff';
}

/** A rounded rectangle as a path (no `roundRect`: iOS 16.0–16.3 has none). */
function rounded(ctx: Ctx, x: number, y: number, w: number, h: number, r: number): void {
  const k = Math.max(0, Math.min(r, w / 2, h / 2));
  ctx.beginPath();
  ctx.moveTo(x + k, y);
  ctx.arcTo(x + w, y, x + w, y + h, k);
  ctx.arcTo(x + w, y + h, x, y + h, k);
  ctx.arcTo(x, y + h, x, y, k);
  ctx.arcTo(x, y, x + w, y, k);
  ctx.closePath();
}

/**
 * Draws a text in the pixels of the source (the caller set the transform):
 * centred lines; on a plate of its colour with white or near-black letters;
 * outlined with a line that reads round it; or plain, a light colour with a
 * soft shadow so white letters on a white wall can still be read.
 */
export function drawText(ctx: Ctx, item: TextItem, lay: TextLayout, family: string): void {
  if (lay.lines.every((l) => l === '')) return;
  const { size } = item;
  ctx.save();
  ctx.translate(item.at.x, item.at.y);
  ctx.rotate(item.angle);
  ctx.scale(item.scale, item.scale);
  ctx.font = fontOf(size, family);
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  const lh = LINE_HEIGHT * size;
  const top = (-(lay.lines.length - 1) / 2) * lh;
  const on = readableOn(item.color);
  if (item.style === 'plate') {
    ctx.fillStyle = item.color;
    rounded(ctx, -lay.box.w / 2, -lay.box.h / 2, lay.box.w, lay.box.h, 0.4 * size);
    ctx.fill();
  }
  if (item.style === 'outline') {
    ctx.strokeStyle = on;
    ctx.lineWidth = OUTLINE * size;
    ctx.lineJoin = 'round';
    lay.lines.forEach((l, i) => ctx.strokeText(l, 0, top + i * lh));
  }
  if (item.style === 'plain' && on === '#111111') {
    // A shadow is measured in the pixels of the device, whatever the transform: take its scale.
    const m = typeof ctx.getTransform === 'function' ? ctx.getTransform() : null;
    const k = m ? Math.hypot(m.a, m.b) : 1;
    ctx.shadowColor = 'rgba(0, 0, 0, 0.45)';
    ctx.shadowBlur = 0.18 * size * k;
    ctx.shadowOffsetY = 0.04 * size * k;
  }
  ctx.fillStyle = item.style === 'plate' ? on : item.color;
  lay.lines.forEach((l, i) => ctx.fillText(l, 0, top + i * lh));
  ctx.restore();
}
