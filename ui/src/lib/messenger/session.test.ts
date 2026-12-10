// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { MessengerStatus } from './api';
import { readUntil, sessionCameUp, unlockedIn } from './session';

const status = (session_active: boolean, secrets_unlocked = true) =>
  ({ compiled: true, enabled: true, error: null, runtime: { session_active, secrets_unlocked } }) as unknown as MessengerStatus;

describe('the session of the account coming up (F14, F15 of the QA of 2026-12-10)', () => {
  it('is told once, when the session is up and was not', () => {
    expect(sessionCameUp(null, status(true))).toBe(true);
    expect(sessionCameUp(status(false), status(true))).toBe(true);
    expect(sessionCameUp(status(true), status(true))).toBe(false);
    expect(sessionCameUp(status(true), status(false))).toBe(false);
    expect(sessionCameUp(status(false), null)).toBe(false);
  });

  it('reads the status after an unlock until the store of secrets is open, not a minute later', async () => {
    const answers = [status(false, false), status(false, false), status(true, true)];
    let reads = 0;
    const gaps: number[] = [];
    const got = await readUntil(async () => answers[reads++], unlockedIn, 10, 300, async (ms) => void gaps.push(ms));
    expect(unlockedIn(got)).toBe(true);
    expect(reads).toBe(3);
    expect(gaps).toEqual([300, 300]);
  });

  it('gives the last answer when the wait ran out, and tries again after a read that failed', async () => {
    let reads = 0;
    const read = async () => {
      reads++;
      if (reads === 1) throw new Error('vault_locked');
      return status(false, false);
    };
    const got = await readUntil(read, unlockedIn, 3, 1, async () => {});
    expect(reads).toBe(3);
    expect(unlockedIn(got)).toBe(false);
    expect(await readUntil(async () => { throw new Error('down'); }, unlockedIn, 2, 1, async () => {})).toBeNull();
  });
});
