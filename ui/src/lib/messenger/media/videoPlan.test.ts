// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What a picked video becomes at the level of its sending (the owner,
// 2026-12-20): the runtime's plan of it, asked once for a file and a level,
// read as «212 MB → ≈ 8 MB», the size alone, or «not compressed» where this
// device sends videos as they are. Anything that is not a plan is a video
// that goes as it is.

import { describe, expect, it, vi } from 'vitest';
import { asPlan, noPlan, planAsker, planLabel, PlanCache, RETRY_AFTER, type AskPlan, type VideoPlan } from './videoPlan';
import { VideoPlans } from './videoPlans.svelte';
import { levelOf } from './photoQuality';
import apiSource from '../api.ts?raw';

const MB = 1024 * 1024;
const fmt = (n: number) => `${Math.round(n / MB)} MB`;
const plan = (over: Partial<VideoPlan> = {}): VideoPlan => ({ transcoder: true, as_is: false, size: 212 * MB, expected: 8 * MB, duration_ms: 60_000, ...over });
/** The answers already given have run their `then`s (a few turns of the microtask queue, no clock). */
async function settle() {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}

describe('the answer of the runtime', () => {
  it('is read as it is written', () => {
    expect(asPlan(plan(), 1)).toEqual(plan());
  });

  it('is a video that goes as it is when it is not a plan: nothing, an older core, a broken answer', () => {
    for (const raw of [undefined, null, 'x', 42, {}, { transcoder: true }, { as_is: true }, { transcoder: 'yes', as_is: false }]) {
      expect(asPlan(raw, 5 * MB), JSON.stringify(raw)).toEqual(noPlan(5 * MB));
    }
    expect(noPlan(5 * MB)).toEqual({ transcoder: false, as_is: true, size: 5 * MB, expected: null, duration_ms: null });
  });

  it('a path the runtime refuses (not picked, `content://`, no driver) answers size 0: the size the page knows stands, never «0 B»', () => {
    const refused = { transcoder: true, as_is: true, size: 0, expected: null, duration_ms: null };
    expect(asPlan(refused, 212 * MB)).toMatchObject({ size: 212 * MB, as_is: true });
    expect(planLabel(asPlan(refused, 212 * MB), 'sd', 212 * MB, fmt).line).toBe('212 MB');
    // A channel's tray knows no size: nothing is said, never a size of nothing.
    expect(planLabel(asPlan(refused, 0), 'sd', 0, fmt)).toMatchObject({ size: '', line: '' });
    expect(planLabel(asPlan({ ...refused, transcoder: false }, 0), 'sd', 0, fmt).line).toBe('');
  });

  it('keeps the size the page knows when it tells none, and no expected size for a file that goes as it is', () => {
    expect(asPlan({ transcoder: true, as_is: false, size: 0, expected: 8 * MB }, 212 * MB).size).toBe(212 * MB);
    expect(asPlan({ transcoder: true, as_is: true, size: 3 * MB, expected: 3 * MB }, 0).expected).toBeNull();
    expect(asPlan({ transcoder: true, as_is: false, size: 3 * MB, expected: -1, duration_ms: NaN }, 0)).toMatchObject({ expected: null, duration_ms: null });
  });
});

describe('the plans of a session', () => {
  it('asks a file once for each level: a level chosen back and forth reads nothing again', async () => {
    const ask = vi.fn(async (_path: string, quality: string) => plan({ expected: quality === 'hd' ? 20 * MB : 8 * MB }));
    const cache = new PlanCache(ask);
    expect(cache.peek('/v.mp4', 'sd')).toBeUndefined();
    const a = cache.get('/v.mp4', 'sd', 212 * MB);
    const b = cache.get('/v.mp4', 'sd', 212 * MB);
    expect(a).toBe(b);
    await a;
    await cache.get('/v.mp4', 'hd', 212 * MB);
    await cache.get('/v.mp4', 'sd', 212 * MB);
    await cache.get('/v.mp4', 'hd', 212 * MB);
    expect(ask.mock.calls).toEqual([['/v.mp4', 'sd'], ['/v.mp4', 'hd']]);
    expect(cache.peek('/v.mp4', 'sd')?.expected).toBe(8 * MB);
    expect(cache.peek('/v.mp4', 'hd')?.expected).toBe(20 * MB);
  });

  it('keeps no failure: the next need after a while asks again, and its answer is kept', async () => {
    vi.useFakeTimers();
    try {
      const ask = vi.fn<AskPlan>().mockRejectedValueOnce(new Error('err.not_ready')).mockResolvedValue(plan());
      const cache = new PlanCache(ask);
      expect(await cache.get('/v.mp4', 'sd', 7 * MB)).toBeNull();
      expect(cache.peek('/v.mp4', 'sd')).toBeUndefined();
      expect(cache.hasFailed('/v.mp4', 'sd')).toBe(true);
      // A page drawn again at once asks nothing.
      expect(cache.due('/v.mp4', 'sd')).toBe(false);
      vi.advanceTimersByTime(RETRY_AFTER);
      expect(cache.due('/v.mp4', 'sd')).toBe(true);
      expect(await cache.get('/v.mp4', 'sd', 7 * MB)).toEqual(plan());
      expect(cache.peek('/v.mp4', 'sd')).toEqual(plan());
      expect(cache.hasFailed('/v.mp4', 'sd')).toBe(false);
      expect(cache.due('/v.mp4', 'sd')).toBe(false);
      expect(ask).toHaveBeenCalledTimes(2);
      // A failure says nothing of the device; the answer does.
      expect(cache.transcoderKnown()).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a broken answer (an older core answers nothing) is a failure too, never a video pinned «as it is»', async () => {
    const cache = new PlanCache(async () => undefined);
    expect(await cache.get('/v.mp4', 'sd', 7 * MB)).toBeNull();
    expect(cache.peek('/v.mp4', 'sd')).toBeUndefined();
    expect(cache.transcoderKnown()).toBeNull();
  });

  it('learns whether this device compresses videos from any answer; asked with no file when nothing was asked yet', async () => {
    const phone = new PlanCache(async (path) => (path ? plan({ as_is: true, expected: null }) : plan()));
    await phone.get('/small.mp4', 'sd', MB);
    expect(phone.transcoderKnown()).toBe(true);

    const computer = vi.fn(async () => plan({ transcoder: false, as_is: true, expected: null }));
    const desk = new PlanCache(computer);
    expect(desk.transcoderKnown()).toBeNull();
    expect(await desk.transcoder()).toBe(false);
    expect(await desk.transcoder()).toBe(false);
    expect(computer.mock.calls).toEqual([['', 'sd']]);
    expect(desk.transcoderKnown()).toBe(false);
    expect(desk.transcoderDue()).toBe(false);
  });

  it('asks the device again after a failure, not sooner than the guard', async () => {
    vi.useFakeTimers();
    try {
      const ask = vi.fn<AskPlan>().mockRejectedValueOnce(new Error('err.not_ready')).mockResolvedValue(plan());
      const cache = new PlanCache(ask);
      expect(await cache.transcoder()).toBeNull();
      expect(cache.transcoderKnown()).toBeNull();
      expect(cache.transcoderDue()).toBe(false);
      expect(await cache.transcoder()).toBeNull();
      expect(ask).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(RETRY_AFTER);
      expect(cache.transcoderDue()).toBe(true);
      expect(await cache.transcoder()).toBe(true);
      expect(cache.transcoderKnown()).toBe(true);
      expect(ask).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('the words of a picked video', () => {
  it('say the size and what it becomes when it is compressed', () => {
    expect(planLabel(plan(), 'sd', 212 * MB, fmt)).toEqual({ size: '212 MB', to: '≈ 8 MB', line: '212 MB → ≈ 8 MB', uncompressed: false, pending: false });
  });

  it('say the size alone when it goes as it is here at this level, or nobody knows what it becomes', () => {
    expect(planLabel(plan({ as_is: true, expected: null }), 'sd', 212 * MB, fmt).line).toBe('212 MB');
    expect(planLabel(plan({ expected: null }), 'hd', 212 * MB, fmt).line).toBe('212 MB');
    expect(planLabel(plan({ as_is: true, expected: null }), 'full', 212 * MB, fmt)).toMatchObject({ line: '212 MB', uncompressed: false });
  });

  it('say «not compressed» where this device does not compress videos and a level was chosen; at Full the size alone', () => {
    const desk = noPlan(212 * MB);
    expect(planLabel(desk, 'sd', 212 * MB, fmt)).toMatchObject({ line: '212 MB', to: '', uncompressed: true });
    expect(planLabel(desk, 'hd', 212 * MB, fmt).uncompressed).toBe(true);
    expect(planLabel(desk, 'full', 212 * MB, fmt).uncompressed).toBe(false);
  });

  it('say the size while the plan is asked, and keep the place of what comes', () => {
    expect(planLabel(undefined, 'sd', 212 * MB, fmt)).toEqual({ size: '212 MB', to: '', line: '212 MB', uncompressed: false, pending: true });
    // A channel's tray knows no size before the plan tells it.
    expect(planLabel(undefined, 'sd', 0, fmt).line).toBe('');
    expect(planLabel(plan({ size: 0 }), 'sd', 0, fmt).line).toBe('');
  });

  it('say the size alone when the question failed: nothing promised, no place kept, never «not compressed»', () => {
    expect(planLabel(null, 'sd', 212 * MB, fmt)).toEqual({ size: '212 MB', to: '', line: '212 MB', uncompressed: false, pending: false });
  });

  it('a video «Файл» gave goes at Full: never compressed, never «not compressed»', () => {
    const level = levelOf({ asFile: true }, 'sd');
    expect(level).toBe('full');
    expect(planLabel(noPlan(212 * MB), level, 212 * MB, fmt).uncompressed).toBe(false);
    expect(planLabel(plan({ as_is: true, expected: null }), level, 212 * MB, fmt).to).toBe('');
  });
});

describe('the book a page reads', () => {
  it('asks a plan when a tile first wants it and has it when the answer came', async () => {
    const ask = vi.fn(async () => plan());
    const book = new VideoPlans(ask);
    expect(book.of('/v.mp4', 'sd', 212 * MB)).toBeUndefined();
    expect(book.of('/v.mp4', 'sd', 212 * MB)).toBeUndefined();
    await settle();
    expect(book.of('/v.mp4', 'sd', 212 * MB)).toEqual(plan());
    expect(ask).toHaveBeenCalledTimes(1);
    expect(book.transcoder).toBe(true);
  });

  it('asks nothing for a file with no path yet', () => {
    const ask = vi.fn(async () => plan());
    expect(new VideoPlans(ask).of('', 'sd', 0)).toBeUndefined();
    expect(ask).not.toHaveBeenCalled();
  });

  it('shows no choice for videos until the device said it compresses them', async () => {
    const book = new VideoPlans(async () => noPlan(0));
    expect(book.transcoder).toBe(false);
    await settle();
    expect(book.transcoder).toBe(false);
  });

  it('a device question that failed once does not hide the choice for the session: the next need after the guard sees the transcoder', async () => {
    vi.useFakeTimers();
    try {
      const ask = vi.fn<AskPlan>().mockRejectedValueOnce(new Error('err.not_ready')).mockResolvedValue(plan());
      const book = new VideoPlans(ask);
      expect(book.transcoder).toBe(false);
      await settle();
      // Drawn again at once: no question, no choice yet.
      expect(book.transcoder).toBe(false);
      expect(ask).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(RETRY_AFTER);
      expect(book.transcoder).toBe(false);
      await settle();
      expect(book.transcoder).toBe(true);
      expect(ask).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a plan whose question failed is `null` until it is due, then asked again', async () => {
    vi.useFakeTimers();
    try {
      const ask = vi.fn<AskPlan>().mockRejectedValueOnce(new Error('err.not_ready')).mockResolvedValue(plan());
      const book = new VideoPlans(ask);
      expect(book.of('/v.mp4', 'sd', 212 * MB)).toBeUndefined();
      await settle();
      expect(book.of('/v.mp4', 'sd', 212 * MB)).toBeNull();
      expect(book.of('/v.mp4', 'sd', 212 * MB)).toBeNull();
      expect(ask).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(RETRY_AFTER);
      expect(book.of('/v.mp4', 'sd', 212 * MB)).toBeNull();
      await settle();
      expect(book.of('/v.mp4', 'sd', 212 * MB)).toEqual(plan());
      expect(ask).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('the command', () => {
  it('is named by the asker: a module with its own picked files names its own', async () => {
    const call = vi.fn(async () => plan());
    await planAsker(call, 'channel_video_plan')('/v.mp4', 'hd');
    expect(call).toHaveBeenCalledWith('channel_video_plan', { path: '/v.mp4', quality: 'hd' });
  });

  it('is `messenger_video_plan` with the path and the level', () => {
    expect(apiSource).toMatch(/videoPlan: \(path: string, quality: PhotoQuality\) => invoke<unknown>\('messenger_video_plan', \{ path, quality \}\)/);
  });
});
