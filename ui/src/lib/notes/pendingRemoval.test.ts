// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { removalLeft } from './pendingRemoval';

const H = 3_600_000;
const DAY = 24 * H;
const NOW = 1_800_000_000_000;

describe('removalLeft', () => {
  it('counts nothing left as today', () => {
    expect(removalLeft(NOW, NOW)).toEqual({ today: true, days: 0 });
  });
  it('counts an hour as today', () => {
    expect(removalLeft(NOW + H, NOW)).toEqual({ today: true, days: 0 });
  });
  it('counts 23 h 59 m as today', () => {
    expect(removalLeft(NOW + DAY - 60_000, NOW)).toEqual({ today: true, days: 0 });
  });
  it('counts exactly one day as 1 day', () => {
    expect(removalLeft(NOW + DAY, NOW)).toEqual({ today: false, days: 1 });
  });
  it('rounds 6.5 days up to 7', () => {
    expect(removalLeft(NOW + 6.5 * DAY, NOW)).toEqual({ today: false, days: 7 });
  });
  it('counts a time in the past as today, never negative', () => {
    expect(removalLeft(NOW - 5 * DAY, NOW)).toEqual({ today: true, days: 0 });
  });
});
