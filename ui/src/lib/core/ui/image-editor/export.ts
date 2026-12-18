// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the edited picture becomes on «Готово»: how large it may be, which
// type of file and which name it gets, and the canvas read as a file. A
// picture that leaves is never larger than a phone's canvas can hold nor than
// a chat needs; a PNG stays a PNG (a screenshot keeps its sharp letters and
// its see-through parts), anything else becomes a JPEG.

import type { Size } from './types';

/** The longer side of what leaves, in pixels. */
export const OUT_MAX_SIDE = 2560;
/** The most pixels of what leaves: an older iPhone's canvas holds 4096 × 4096 and no more. */
export const OUT_MAX_AREA = 16_000_000;
export const JPEG_QUALITY = 0.92;

/** Pixels that leave per source pixel (1 at most) so that neither the side nor the area passes its limit. */
export function outScale(out: Size, maxSide = OUT_MAX_SIDE, maxArea = OUT_MAX_AREA): number {
  const w = Math.max(out.w, 1);
  const h = Math.max(out.h, 1);
  return Math.min(1, maxSide / Math.max(w, h), Math.sqrt(maxArea / (w * h)));
}

/** The size at `scale` in whole pixels, never below 1 × 1 and never over what the scale allows. */
export function outPixels(out: Size, scale: number): Size {
  // The small allowance keeps 2560 from becoming 2559 by a rounding error of the scale.
  const px = (v: number) => Math.max(1, Math.floor(v * scale + 1e-6));
  return { w: px(out.w), h: px(out.h) };
}

export type OutType = 'image/jpeg' | 'image/png';

/** A PNG (by its type, or by the name's extension when the type is not known) stays a PNG; anything else becomes a JPEG. */
export function outType(mime: string | undefined, name: string): OutType {
  const m = mime?.split(';')[0].trim().toLowerCase();
  if (m) return m === 'image/png' ? 'image/png' : 'image/jpeg';
  return /\.png$/i.test(name.trim()) ? 'image/png' : 'image/jpeg';
}

/** The name with the extension of `type`; path separators, control characters and dots at the ends go, an empty name becomes `image`. */
export function outName(name: string, type: OutType): string {
  // eslint-disable-next-line no-control-regex
  const clean = name.replace(/[/\\\u0000-\u001f\u007f]/g, '').trim();
  const dot = clean.lastIndexOf('.');
  const base = (dot >= 0 ? clean.slice(0, dot) : clean).replace(/^[.\s]+|[.\s]+$/g, '');
  return `${base || 'image'}.${type === 'image/png' ? 'png' : 'jpg'}`;
}

/** The type of the source: the hint, else the Blob's own, else the one a `data:` address names. */
export function sourceMime(src: string | Blob, hint?: string): string | undefined {
  if (hint) return hint;
  if (typeof src !== 'string') return src.type || undefined;
  const m = /^data:([^;,]*)/i.exec(src);
  return m?.[1] ? m[1].toLowerCase() : undefined;
}

/** A canvas as a file. A webview that cannot write the asked type gives a PNG instead (WebKit and WebP): the type that came is what is told. */
export function canvasBlob(
  canvas: { toBlob(cb: (b: Blob | null) => void, type?: string, quality?: number): void },
  type: OutType,
  quality = JPEG_QUALITY,
): Promise<Blob> {
  return new Promise((resolve, reject) => {
    try {
      canvas.toBlob(
        (b) => (b ? resolve(b) : reject(new Error('imged.export_failed'))),
        type,
        type === 'image/jpeg' ? quality : undefined,
      );
    } catch {
      // A canvas that cannot be read (a picture of another origin) throws here.
      reject(new Error('imged.export_failed'));
    }
  });
}
