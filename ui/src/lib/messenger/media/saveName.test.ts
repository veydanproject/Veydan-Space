// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { saveName } from './saveName';

const now = new Date(2026, 11, 24, 9, 5, 7);

describe('the name a photo is saved under', () => {
  it('a camera name that tells the day of the shot gives way to the moment of the saving', () => {
    expect(saveName('IMG_20210301_101500.jpg', 'image', now)).toBe('IMG_20261224_090507.jpg');
    expect(saveName('PXL_20210301_101500123.MP.jpg', 'image', now)).toBe('IMG_20261224_090507.jpg');
    expect(saveName('Screenshot_2021-03-01-10-15-00.png', 'image', now)).toBe('IMG_20261224_090507.png');
    expect(saveName('photo_2021.03.01.webp', 'image', now)).toBe('IMG_20261224_090507.webp');
    expect(saveName('VID_20210301_101500.mp4', 'video', now)).toBe('VID_20261224_090507.mp4');
  });

  it('a name with no day in it is the user\'s and stays', () => {
    expect(saveName('holiday.jpg', 'image', now)).toBe('holiday.jpg');
    expect(saveName('IMG_0042.JPG', 'image', now)).toBe('IMG_0042.JPG');
    expect(saveName('scheme-v2.png', 'image', now)).toBe('scheme-v2.png');
    // Digits that are no day: a month 13, a counter longer than a day.
    expect(saveName('20211301.jpg', 'image', now)).toBe('20211301.jpg');
    expect(saveName('1234567890123.jpg', 'image', now)).toBe('1234567890123.jpg');
  });

  it('a file that is no photo and no video keeps its name', () => {
    expect(saveName('report_20210301.pdf', 'file', now)).toBe('report_20210301.pdf');
    expect(saveName('voice_20210301.ogg', 'voice', now)).toBe('voice_20210301.ogg');
  });
});
