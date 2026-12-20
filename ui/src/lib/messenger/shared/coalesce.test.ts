// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// One read at a time, and one more after it: a burst of asks never starts
// two runs at once, and what was asked during a run is run once after it.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { coalesce } from './coalesce';

/** A work whose runs end when the test says; how many started, how many at once at most. */
function held() {
  const ends: ((fail?: boolean) => void)[] = [];
  let now = 0;
  const stats = { started: 0, most: 0 };
  const work = vi.fn(
    () =>
      new Promise<void>((done, fail) => {
        stats.started++;
        now++;
        stats.most = Math.max(stats.most, now);
        ends.push((bad) => {
          now--;
          if (bad) fail(new Error('down'));
          else done();
        });
      }),
  );
  /** Ends the oldest run under way. */
  const end = async (bad = false) => {
    ends.shift()!(bad);
    await vi.advanceTimersByTimeAsync(0);
  };
  return { work, stats, end, pending: () => ends.length };
}

describe('coalesce', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('runs once after the delay for a burst of asks', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 200 });
    for (let i = 0; i < 50; i++) c.schedule();
    await vi.advanceTimersByTimeAsync(199);
    expect(h.stats.started).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.stats.started).toBe(1);
    await h.end();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(h.stats.started).toBe(1);
    expect(c.busy).toBe(false);
  });

  it('folds asks during a run into one run that starts only after it ended', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 150 });
    c.schedule();
    await vi.advanceTimersByTimeAsync(150);
    expect(h.stats.started).toBe(1);
    for (let i = 0; i < 50; i++) c.schedule();
    // However long the run takes, the next one waits for it.
    await vi.advanceTimersByTimeAsync(5_000);
    expect(h.stats.started).toBe(1);
    await h.end();
    await vi.advanceTimersByTimeAsync(149);
    expect(h.stats.started).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.stats.started).toBe(2);
    await h.end();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(h.stats.started).toBe(2);
    expect(h.stats.most).toBe(1);
  });

  it('never runs twice at once, whatever the pattern of asks', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 100 });
    for (let step = 0; step < 40; step++) {
      c.schedule();
      await vi.advanceTimersByTimeAsync(37);
      if (step % 3 === 0 && h.pending()) await h.end();
    }
    while (h.pending()) {
      await h.end();
      await vi.advanceTimersByTimeAsync(1000);
    }
    expect(h.stats.most).toBe(1);
    expect(c.busy).toBe(false);
  });

  it('goes on after a run that failed', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 50 });
    c.schedule();
    await vi.advanceTimersByTimeAsync(50);
    c.schedule();
    await h.end(true);
    await vi.advanceTimersByTimeAsync(50);
    expect(h.stats.started).toBe(2);
    await h.end();
    c.schedule();
    await vi.advanceTimersByTimeAsync(50);
    expect(h.stats.started).toBe(3);
    await h.end();
  });

  it('goes on after a work that threw before its promise', async () => {
    let calls = 0;
    const c = coalesce(() => {
      calls++;
      if (calls === 1) throw new Error('at once');
    }, { delay: 10 });
    c.schedule();
    await vi.advanceTimersByTimeAsync(10);
    c.schedule();
    await vi.advanceTimersByTimeAsync(10);
    expect(calls).toBe(2);
  });

  it('drops what waits on cancel, lets the run under way end, and works again after', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 100 });
    c.schedule();
    c.cancel();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.stats.started).toBe(0);
    c.schedule();
    await vi.advanceTimersByTimeAsync(100);
    c.schedule();
    c.cancel();
    await h.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.stats.started).toBe(1);
    c.schedule();
    await vi.advanceTimersByTimeAsync(100);
    expect(h.stats.started).toBe(2);
    await h.end();
  });

  it('with a gap: the first ask runs at once, then at most one run per gap, the last ask always run', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 0, gap: 1000 });
    c.schedule();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.stats.started).toBe(1);
    await h.end();
    // 30 asks over the next second.
    for (let i = 0; i < 30; i++) {
      c.schedule();
      await vi.advanceTimersByTimeAsync(33);
    }
    expect(h.stats.started).toBe(1);
    await vi.advanceTimersByTimeAsync(10);
    expect(h.stats.started).toBe(2);
    await h.end();
    await vi.advanceTimersByTimeAsync(5000);
    expect(h.stats.started).toBe(2);
  });

  it('waits no longer than the gap when the clock was set back', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 0, gap: 1000 });
    c.schedule();
    await vi.advanceTimersByTimeAsync(0);
    await h.end();
    vi.setSystemTime(Date.now() - 60_000);
    c.schedule();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.stats.started).toBe(2);
    await h.end();
  });

  it('flush starts what waits now, or right after the run under way', async () => {
    const h = held();
    const c = coalesce(h.work, { delay: 0, gap: 1000 });
    c.flush();
    expect(h.stats.started).toBe(0);
    c.schedule();
    await vi.advanceTimersByTimeAsync(0);
    await h.end();
    c.schedule();
    c.flush();
    expect(h.stats.started).toBe(2);
    c.schedule();
    c.flush();
    expect(h.stats.started).toBe(2);
    await h.end();
    expect(h.stats.started).toBe(3);
    await h.end();
    expect(h.stats.most).toBe(1);
  });
});
