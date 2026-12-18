// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { canEditViewed, editable, replaceByKey } from './edit';

describe('editable', () => {
  it('takes the still pictures by their type', () => {
    for (const m of ['image/jpeg', 'image/png', 'image/webp', 'image/bmp', 'image/avif']) expect(editable('x', m)).toBe(true);
    expect(editable('x', 'IMAGE/PNG')).toBe(true);
    expect(editable('x', 'image/png; charset=binary')).toBe(true);
  });

  it('refuses what would lose or cannot be drawn', () => {
    for (const m of ['image/gif', 'image/svg+xml', 'image/heic', 'image/heif', 'video/mp4', 'application/pdf']) expect(editable('a.png', m)).toBe(false);
  });

  it('goes by the name when no type is known', () => {
    for (const n of ['a.jpg', 'a.jpeg', 'a.png', 'a.webp', 'a.bmp', 'a.avif', 'photo.final.png']) expect(editable(n)).toBe(true);
    expect(editable('a.png', null)).toBe(true);
    expect(editable('a.png', '')).toBe(true);
  });

  it('reads an upper-case extension', () => {
    expect(editable('IMG_1.JPG')).toBe(true);
    expect(editable('IMG_1.PnG')).toBe(true);
  });

  it('refuses a name with no extension or another one', () => {
    for (const n of ['', 'photo', 'photo.', '.png.txt', 'a.gif', 'a.GIF', 'a.svg', 'a.heic', 'a.HEIC', 'a.pdf']) expect(editable(n)).toBe(false);
  });
});

describe('replaceByKey', () => {
  const tray = [{ key: 1, file: 'a' }, { key: 2, file: 'b' }, { key: 3, file: 'c' }];

  it('puts the new file in the same place and key', () => {
    expect(replaceByKey(tray, 2, { file: 'B' })).toEqual([{ key: 1, file: 'a' }, { key: 2, file: 'B' }, { key: 3, file: 'c' }]);
  });

  it('drops the result when the entry is gone', () => {
    const rest = tray.filter((x) => x.key !== 2);
    expect(replaceByKey(rest, 2, { file: 'B' })).toBe(rest);
  });

  it('leaves the others as they were', () => {
    const out = replaceByKey(tray, 3, { file: 'C' });
    expect(out[0]).toBe(tray[0]);
    expect(out[1]).toBe(tray[1]);
    expect(tray[2].file).toBe('c');
  });
});

describe('canEditViewed', () => {
  const photo = { kind: 'image', name: 'a.jpg' };
  it('shows the brush for an editable still picture when the screen offers it', () => {
    expect(canEditViewed(photo, true)).toBe(true);
  });
  it('hides it without the offer, for a video, a gif, a picture the phone cannot show, or nothing shown', () => {
    expect(canEditViewed(photo, false)).toBe(false);
    expect(canEditViewed({ kind: 'video', name: 'a.mp4' }, true)).toBe(false);
    expect(canEditViewed({ kind: 'image', name: 'a.gif' }, true)).toBe(false);
    expect(canEditViewed(photo, true, true)).toBe(false);
    expect(canEditViewed(null, true)).toBe(false);
  });
});
