// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { addItem, newDoc, turnBy } from './model';
import { decodeDataUrl, resultOf, untouched, type Written } from './source';
import type { OutType } from './export';
import type { Stroke } from './types';

const bytes = async (b: Blob) => [...new Uint8Array(await b.arrayBuffer())];
const PNG_SIGN = [137, 80, 78, 71, 13, 10, 26, 10];

describe('the bytes of a data address', () => {
  it('come out of base64 with the type', async () => {
    const b = decodeDataUrl('data:image/png;base64,iVBORw0KGgo=')!;
    expect(b.type).toBe('image/png');
    expect(await bytes(b)).toEqual(PNG_SIGN);
    const t = decodeDataUrl('data:Text/Plain;charset=utf-8;base64,aGk=')!;
    expect(t.type).toBe('text/plain');
    expect(await t.text()).toBe('hi');
  });

  it('come out of percent-encoding', async () => {
    const b = decodeDataUrl('data:image/svg+xml,%3Csvg%2F%3E')!;
    expect(b.type).toBe('image/svg+xml');
    expect(await b.text()).toBe('<svg/>');
    expect(await decodeDataUrl('data:,')!.text()).toBe('');
  });

  it('are none for another address or a broken one', () => {
    expect(decodeDataUrl('blob:http://localhost/1')).toBeNull();
    expect(decodeDataUrl('https://example.org/a.png')).toBeNull();
    expect(decodeDataUrl('data:image/png;base64,@@@')).toBeNull();
    expect(decodeDataUrl('data:image/png,%E0%A4%A')).toBeNull();
  });
});

describe('the source untouched', () => {
  it('is the Blob as it came, or the bytes of a data address; a blob address cannot be read', async () => {
    const blob = new Blob(['x'], { type: 'image/webp' });
    expect(untouched({ src: blob, name: 'a.webp' })).toBe(blob);
    expect(await bytes(untouched({ src: 'data:image/png;base64,iVBORw0KGgo=', name: 'a.png' })!)).toEqual(PNG_SIGN);
    expect(untouched({ src: 'blob:http://localhost/1', name: 'a.png' })).toBeNull();
  });
});

describe('what «Готово» gives back', () => {
  const doc = newDoc({ w: 2560, h: 1920 });
  const natural = { w: 4032, h: 3024 };
  const line: Stroke = { kind: 'stroke', id: 1, ink: 'pen', color: '#fff', width: 3, points: [{ x: 1, y: 1 }] };
  const writer = (type: string) => {
    const asked: OutType[] = [];
    const write = async (t: OutType): Promise<Written> => {
      asked.push(t);
      return { blob: new Blob(['y'], { type }), width: 640, height: 480 };
    };
    return { asked, write };
  };

  it('with nothing done, is the source itself, its name and its own size', async () => {
    const blob = new Blob(['x'], { type: 'image/heic' });
    const w = writer('image/jpeg');
    const r = await resultOf(doc, { src: blob, name: 'IMG_1.heic' }, natural, w.write);
    expect(r).toEqual({ blob, name: 'IMG_1.heic', width: 4032, height: 3024 });
    expect(w.asked).toEqual([]);
  });

  it('with nothing done to a blob address, is the canvas written', async () => {
    const w = writer('image/png');
    const r = await resultOf(doc, { src: 'blob:http://localhost/1', name: 'shot.png', mime: 'image/png' }, natural, w.write);
    expect(w.asked).toEqual(['image/png']);
    expect(r).toMatchObject({ name: 'shot.png', width: 640, height: 480 });
  });

  it('with something done, is the canvas written in the type of the source, named by what came', async () => {
    for (const changed of [addItem(doc, line), turnBy(doc, 1)]) {
      const w = writer('image/jpeg');
      const r = await resultOf(changed, { src: new Blob(['x'], { type: 'image/heic' }), name: 'IMG_1.heic' }, natural, w.write);
      expect(w.asked).toEqual(['image/jpeg']);
      expect(r.name).toBe('IMG_1.jpg');
    }
    // A webview that cannot write a JPEG gives a PNG: the name says so.
    const png = writer('image/png');
    const r = await resultOf(addItem(doc, line), { src: 'data:image/jpeg;base64,AAAA', name: 'a.jpg' }, natural, png.write);
    expect(png.asked).toEqual(['image/jpeg']);
    expect(r.name).toBe('a.png');
  });
});
