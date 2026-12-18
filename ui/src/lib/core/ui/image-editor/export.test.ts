// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { canvasBlob, JPEG_QUALITY, OUT_MAX_AREA, OUT_MAX_SIDE, outName, outPixels, outScale, outType, sourceMime } from './export';

describe('the size of what leaves', () => {
  it('stays as it is when it fits', () => {
    expect(outScale({ w: 1920, h: 1080 })).toBe(1);
    expect(outPixels({ w: 1920, h: 1080 }, 1)).toEqual({ w: 1920, h: 1080 });
  });

  it('brings the longer side down to the most', () => {
    const out = { w: 4032, h: 3024 };
    const s = outScale(out);
    expect(outPixels(out, s)).toEqual({ w: OUT_MAX_SIDE, h: 1920 });
    const tall = { w: 1000, h: 7000 };
    expect(outPixels(tall, outScale(tall)).h).toBe(OUT_MAX_SIDE);
  });

  it('brings the area down to the most when the sides would pass', () => {
    const out = { w: 6000, h: 6000 };
    const s = outScale(out, 10_000);
    const px = outPixels(out, s);
    expect(px.w * px.h).toBeLessThanOrEqual(OUT_MAX_AREA);
    expect(px.w * px.h).toBeGreaterThan(OUT_MAX_AREA * 0.999);
    expect(outScale({ w: 100, h: 100 }, 1000, 2500)).toBe(0.5);
  });

  it('never passes the most for any side of the picture', () => {
    for (let w = 2555; w < 2700; w += 7) {
      for (const h of [1, 999, 2561, 5000]) {
        const px = outPixels({ w, h }, outScale({ w, h }));
        expect(Math.max(px.w, px.h)).toBeLessThanOrEqual(OUT_MAX_SIDE);
        expect(px.w * px.h).toBeLessThanOrEqual(OUT_MAX_AREA);
      }
    }
    // With a side limit that never binds, the area alone: rounding up must not pass it.
    for (const [w, h] of [[5001, 3001], [7777, 4321], [9999, 9997], [12_345, 1_789]]) {
      const px = outPixels({ w, h }, outScale({ w, h }, 100_000));
      expect(px.w * px.h, `${w}×${h}`).toBeLessThanOrEqual(OUT_MAX_AREA);
    }
  });

  it('is never less than one pixel', () => {
    expect(outPixels({ w: 20_000, h: 1 }, outScale({ w: 20_000, h: 1 }))).toEqual({ w: OUT_MAX_SIDE, h: 1 });
    expect(outPixels({ w: 0, h: 0 }, 1)).toEqual({ w: 1, h: 1 });
  });
});

describe('the type of what leaves', () => {
  it('keeps a PNG a PNG and makes the rest a JPEG', () => {
    expect(outType('image/png', 'x.jpg')).toBe('image/png');
    expect(outType('IMAGE/PNG; charset=binary', 'x')).toBe('image/png');
    expect(outType('image/jpeg', 'shot.png')).toBe('image/jpeg');
    expect(outType('image/webp', 'a.webp')).toBe('image/jpeg');
    expect(outType('image/heic', 'IMG_1.HEIC')).toBe('image/jpeg');
  });

  it('goes by the name when the type is not known', () => {
    expect(outType(undefined, 'shot.PNG')).toBe('image/png');
    expect(outType('', 'shot.png')).toBe('image/png');
    expect(outType(undefined, 'photo.jpeg')).toBe('image/jpeg');
    expect(outType(undefined, 'png')).toBe('image/jpeg');
    expect(outType(undefined, '')).toBe('image/jpeg');
  });
});

describe('the name of what leaves', () => {
  it('takes the extension of the type', () => {
    expect(outName('IMG_1.heic', 'image/jpeg')).toBe('IMG_1.jpg');
    expect(outName('shot.PNG', 'image/png')).toBe('shot.png');
    expect(outName('photo', 'image/jpeg')).toBe('photo.jpg');
    expect(outName('archive.tar.gz', 'image/jpeg')).toBe('archive.tar.jpg');
  });

  it('is `image` when there is no name', () => {
    expect(outName('', 'image/jpeg')).toBe('image.jpg');
    expect(outName('   ', 'image/png')).toBe('image.png');
    expect(outName('..', 'image/jpeg')).toBe('image.jpg');
    expect(outName('.jpg', 'image/jpeg')).toBe('image.jpg');
  });

  it('loses path separators and control characters', () => {
    expect(outName('../../etc/passwd.png', 'image/png')).toBe('etcpasswd.png');
    expect(outName('C:\\Users\\me\\a.png', 'image/jpeg')).toBe('C:Usersmea.jpg');
    expect(outName('a\u0000b\nc\u007f.jpg', 'image/jpeg')).toBe('abc.jpg');
    expect(outName('trip. .jpeg', 'image/jpeg')).toBe('trip.jpg');
  });
});

describe('the type of the source', () => {
  it('is the hint, else the Blob, else the data address', () => {
    expect(sourceMime('data:image/png;base64,AAAA', 'image/webp')).toBe('image/webp');
    expect(sourceMime(new Blob(['x'], { type: 'image/png' }))).toBe('image/png');
    expect(sourceMime(new Blob(['x']))).toBeUndefined();
    expect(sourceMime('data:IMAGE/PNG;base64,AAAA')).toBe('image/png');
    expect(sourceMime('data:image/svg+xml,<svg/>')).toBe('image/svg+xml');
    expect(sourceMime('data:,hello')).toBeUndefined();
    expect(sourceMime('blob:https://x/1')).toBeUndefined();
  });
});

describe('a canvas as a file', () => {
  const canvas = (give: (type?: string) => Blob | null) => {
    const asked: { type?: string; quality?: number }[] = [];
    return {
      asked,
      toBlob(cb: (b: Blob | null) => void, type?: string, quality?: number) {
        asked.push({ type, quality });
        queueMicrotask(() => cb(give(type)));
      },
    };
  };

  it('asks for the type, with the quality for a JPEG only', async () => {
    const c = canvas((type) => new Blob(['x'], { type }));
    expect((await canvasBlob(c, 'image/jpeg')).type).toBe('image/jpeg');
    expect((await canvasBlob(c, 'image/png')).type).toBe('image/png');
    expect(c.asked).toEqual([{ type: 'image/jpeg', quality: JPEG_QUALITY }, { type: 'image/png', quality: undefined }]);
  });

  it('tells the type that came, not the one asked', async () => {
    const c = canvas(() => new Blob(['x'], { type: 'image/png' }));
    expect((await canvasBlob(c, 'image/jpeg', 0.5)).type).toBe('image/png');
    expect(c.asked[0].quality).toBe(0.5);
  });

  it('fails plainly when the canvas gives nothing or cannot be read', async () => {
    await expect(canvasBlob(canvas(() => null), 'image/jpeg')).rejects.toThrow('imged.export_failed');
    const tainted = { toBlob() { throw new Error('SecurityError'); } };
    await expect(canvasBlob(tainted, 'image/png')).rejects.toThrow('imged.export_failed');
  });
});
