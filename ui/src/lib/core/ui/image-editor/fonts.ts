// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The font of the editor's texts is the app's own (`--font-ui`, with the
// Chinese, Japanese and Korean faces in its stack). A canvas does not wait for
// a web font: it draws with a fallback and measures wrong, so the face is
// loaded before the first text is laid out, drawn or written into the file.

import { layout, type TextKit, type TextLayout } from './text';
import type { TextItem } from './types';

/** The app's font stack, as the page has it. */
export function appFamily(): string {
  const v = getComputedStyle(document.documentElement).getPropertyValue('--font-ui').trim();
  return v || 'sans-serif';
}

/** Waits for the first face of `family` at the weight of the texts; a refusal or a missing face only means the fallback draws. */
export async function fontReady(family: string): Promise<void> {
  const first = family.split(',')[0].trim();
  if (!first || typeof document.fonts?.load !== 'function') return;
  try {
    await document.fonts.load(`600 32px ${first}`);
  } catch {
    /* the fallback face draws then */
  }
}

/** The font, its ruler and the layouts of the texts, each kept for its item (a change makes a new item). */
export async function loadTextKit(): Promise<TextKit> {
  const family = appFamily();
  await fontReady(family);
  const ruler = document.createElement('canvas').getContext('2d');
  const sizes = new Map<number, string>();
  const measure = (s: string, px: number): number => {
    if (!ruler) return s.length * px * 0.6;
    let font = sizes.get(px);
    if (!font) sizes.set(px, (font = `600 ${px}px ${family}`));
    if (ruler.font !== font) ruler.font = font;
    return ruler.measureText(s).width;
  };
  const cache = new WeakMap<TextItem, TextLayout>();
  return {
    family,
    measure,
    layout(item) {
      let lay = cache.get(item);
      if (!lay) cache.set(item, (lay = layout(item, measure)));
      return lay;
    },
  };
}
