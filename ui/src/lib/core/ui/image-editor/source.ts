// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The picture the editor was given: read into a canvas at its working size
// (never larger than what may leave), and, when nothing was done to it, its
// own bytes handed back untouched. An address is never fetched: the policy of
// the page may not let a fetch reach `data:`, and an <img> reads it anyway.

import { outName, outPixels, outScale, outType, sourceMime, type OutType } from './export';
import { isEmpty } from './model';
import type { Doc, EditedImage, EditSource, Size } from './types';

/** The bytes of a `data:` address, or null when it is not one or is broken. */
export function decodeDataUrl(src: string): Blob | null {
  const m = /^data:([^,]*?)(;base64)?,(.*)$/is.exec(src);
  if (!m) return null;
  const type = m[1].split(';')[0].trim().toLowerCase();
  try {
    if (m[2]) {
      const bin = atob(m[3].replace(/\s+/g, ''));
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      return new Blob([bytes], { type });
    }
    return new Blob([decodeURIComponent(m[3])], { type });
  } catch {
    return null;
  }
}

/**
 * The source's own bytes, for «Готово» with nothing done: a Blob as it came,
 * a `data:` address decoded. Null for a `blob:` address, which cannot be read
 * without a fetch: the caller writes the canvas then.
 */
export function untouched(source: EditSource): Blob | null {
  if (typeof source.src !== 'string') return source.src;
  return decodeDataUrl(source.src);
}

/** A file written from the canvas, and its size. */
export interface Written {
  blob: Blob;
  width: number;
  height: number;
}

/**
 * What «Готово» gives back. Nothing done: the source's own bytes and name, at
 * its own size, when they can be had. Otherwise the file `write` makes of the
 * type the source asks for, named by the type that came (a webview that
 * cannot write a JPEG gives a PNG).
 */
export async function resultOf(
  doc: Doc,
  source: EditSource,
  natural: Size,
  write: (type: OutType) => Promise<Written>,
): Promise<EditedImage> {
  const same = isEmpty(doc) ? untouched(source) : null;
  if (same) return { blob: same, name: source.name, width: natural.w, height: natural.h };
  const file = await write(outType(sourceMime(source.src, source.mime), source.name));
  const came: OutType = file.blob.type === 'image/png' ? 'image/png' : 'image/jpeg';
  return { blob: file.blob, name: outName(source.name, came), width: file.width, height: file.height };
}

/** The picture read and drawn at its working size, and the size it has itself. */
export interface Loaded {
  photo: HTMLCanvasElement;
  natural: Size;
}

/** Reads the picture through an <img> and draws it once at no more than may leave. */
export async function loadPhoto(src: string | Blob): Promise<Loaded> {
  const owned = typeof src === 'string' ? null : URL.createObjectURL(src);
  const img = new Image();
  try {
    img.decoding = 'async';
    img.src = owned ?? (src as string);
    await img.decode();
    const natural = { w: img.naturalWidth, h: img.naturalHeight };
    if (!natural.w || !natural.h) throw new Error('imged.empty_picture');
    const px = outPixels(natural, outScale(natural));
    const photo = document.createElement('canvas');
    photo.width = px.w;
    photo.height = px.h;
    const ctx = photo.getContext('2d');
    if (!ctx) throw new Error('imged.no_canvas');
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(img, 0, 0, px.w, px.h);
    return { photo, natural };
  } finally {
    img.removeAttribute('src');
    if (owned) URL.revokeObjectURL(owned);
  }
}
