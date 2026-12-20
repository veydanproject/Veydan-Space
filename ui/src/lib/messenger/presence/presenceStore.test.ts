// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Who is shown online follows the runtime's list: a contact removed or
// blocked goes at once, a late beat does not bring them back, and with the
// switch off nobody is shown.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const ALICE = 'aa'.repeat(32);
const BOB = 'bb'.repeat(32);

const api = vi.hoisted(() => {
  const state = { list: [] as { peer: string; seen_at: number; online_until: number }[] };
  return { state, list: vi.fn(async () => state.list.map((p) => ({ ...p }))) };
});
vi.mock('../api', () => ({
  messengerApi: { presence: { list: api.list, foreground: vi.fn(async () => {}) } },
}));

const { presenceStore } = await import('./presenceStore.svelte');

const beat = (peer: string, seen_at: number) => ({
  name: 'presence.updated',
  payload: { peer, seen_at, online_until: seen_at + 80 },
});
/** Past the wait of a read the events asked for, on a clock the test moves itself, and the read answered. */
const settle = () => vi.advanceTimersByTimeAsync(1000);

describe('the presence list', () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    presenceStore.reset();
    api.list.mockClear();
    api.state.list = [
      { peer: ALICE, seen_at: 100, online_until: 180 },
      { peer: BOB, seen_at: 100, online_until: 180 },
    ];
    await presenceStore.load();
  });
  afterEach(() => {
    presenceStore.reset();
    vi.useRealTimers();
  });

  it('takes a beat of a contact it shows', () => {
    presenceStore.handleEvent(beat(ALICE, 130));
    expect(presenceStore.map[ALICE]).toEqual({ seen_at: 130, online_until: 210 });
    expect(api.list).toHaveBeenCalledTimes(1);
  });

  it('drops a contact removed or blocked, and a late beat asks the list again', async () => {
    api.state.list = [{ peer: ALICE, seen_at: 100, online_until: 180 }];
    presenceStore.handleEvent({ name: 'dm.relationship', payload: { peer: BOB } });
    await settle();
    expect(presenceStore.map[BOB]).toBeUndefined();
    presenceStore.handleEvent(beat(BOB, 140));
    await settle();
    expect(presenceStore.map[BOB]).toBeUndefined();
    expect(api.list).toHaveBeenCalledTimes(3);
  });

  it('shows a contact the list has, once its first beat comes', async () => {
    const carol = 'cc'.repeat(32);
    api.state.list.push({ peer: carol, seen_at: 150, online_until: 230 });
    presenceStore.handleEvent(beat(carol, 150));
    await settle();
    expect(presenceStore.map[carol]).toEqual({ seen_at: 150, online_until: 230 });
  });

  it('shows nobody with the switch off, whatever comes late', async () => {
    presenceStore.setSharing(false);
    expect(presenceStore.map).toEqual({});
    presenceStore.handleEvent(beat(ALICE, 130));
    presenceStore.handleEvent({ name: 'presence.keys_changed', payload: { peer: ALICE } });
    await settle();
    expect(presenceStore.map).toEqual({});
    expect(api.list).toHaveBeenCalledTimes(1);
    presenceStore.setSharing(true);
    await settle();
    expect(Object.keys(presenceStore.map).sort()).toEqual([ALICE, BOB]);
  });

  it('reads the list once for a burst of events, never twice at once, and takes the last answer', async () => {
    api.list.mockClear();
    let inFlight = 0;
    let most = 0;
    const answers: (() => void)[] = [];
    api.list.mockImplementation(() => {
      inFlight++;
      most = Math.max(most, inFlight);
      const n = api.list.mock.calls.length;
      return new Promise((done) => answers.push(() => {
        inFlight--;
        done([{ peer: ALICE, seen_at: 100 + n, online_until: 180 + n }]);
      }));
    });
    try {
      for (let i = 0; i < 20; i++) presenceStore.handleEvent({ name: 'presence.keys_changed', payload: { peer: ALICE } });
      await vi.advanceTimersByTimeAsync(1000);
      expect(api.list).toHaveBeenCalledTimes(1);
      // More events while the read is under way: one more read, after it.
      for (let i = 0; i < 20; i++) presenceStore.handleEvent({ name: 'dm.relationship', payload: { peer: BOB } });
      await vi.advanceTimersByTimeAsync(1000);
      expect(api.list).toHaveBeenCalledTimes(1);
      answers.shift()!();
      await vi.advanceTimersByTimeAsync(1000);
      expect(api.list).toHaveBeenCalledTimes(2);
      answers.shift()!();
      await vi.advanceTimersByTimeAsync(1000);
      expect(api.list).toHaveBeenCalledTimes(2);
      expect(most).toBe(1);
      expect(presenceStore.map).toEqual({ [ALICE]: { seen_at: 102, online_until: 182 } });
    } finally {
      api.list.mockImplementation(async () => api.state.list.map((p) => ({ ...p })));
    }
  });

  it('drops an older answer that comes after a newer one, and one that comes after the switch went off', async () => {
    const answers: ((v: { peer: string; seen_at: number; online_until: number }[]) => void)[] = [];
    api.list.mockImplementation(() => new Promise((done) => answers.push(done)));
    try {
      const first = presenceStore.load();
      const second = presenceStore.load();
      answers[1]([{ peer: BOB, seen_at: 300, online_until: 380 }]);
      await second;
      answers[0]([{ peer: ALICE, seen_at: 200, online_until: 280 }]);
      await first;
      expect(presenceStore.map).toEqual({ [BOB]: { seen_at: 300, online_until: 380 } });

      const third = presenceStore.load();
      presenceStore.setSharing(false);
      answers[2]([{ peer: ALICE, seen_at: 400, online_until: 480 }]);
      await third;
      expect(presenceStore.map).toEqual({});
    } finally {
      api.list.mockImplementation(async () => api.state.list.map((p) => ({ ...p })));
    }
  });
});
