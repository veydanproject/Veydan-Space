// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { blurDivisor } from './layers';

describe('the blur', () => {
  it('draws the photo down to about 64 px on its long side, a twelfth at least', () => {
    expect(blurDivisor({ w: 2560, h: 1920 })).toBe(40);
    expect(blurDivisor({ w: 1000, h: 1600 })).toBe(25);
    expect(blurDivisor({ w: 640, h: 480 })).toBe(12);
    expect(blurDivisor({ w: 20, h: 10 })).toBe(12);
  });
});
