// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { afterEach, describe, expect, it, vi } from 'vitest';
import { durationMs, frameTime, posterUrl, videoPoster } from './poster';
import windowSource from '../dm/ChatWindow.svelte?raw';

describe('the frame of a video', () => {
  it('is taken a little after the start, never at zero nor past a second', () => {
    expect(frameTime(0)).toBe(0.1);
    expect(frameTime(NaN)).toBe(0.1);
    expect(frameTime(Infinity)).toBe(0.1);
    expect(frameTime(4)).toBeCloseTo(0.4);
    expect(frameTime(600)).toBe(1);
  });

  it('shows as a JPEG', () => {
    expect(posterUrl({ jpeg: '/9j/', width: 2, height: 1 })).toBe('data:image/jpeg;base64,/9j/');
  });
});

describe('how long the video plays', () => {
  it('is told in whole milliseconds when the webview knows it', () => {
    expect(durationMs(12.3456)).toBe(12346);
    expect(durationMs(0.0004)).toBe(0);
    expect(durationMs(3600)).toBe(3_600_000);
  });

  it('is not told for a stream or a file it cannot read', () => {
    for (const s of [NaN, Infinity, 0, -1]) expect(durationMs(s), String(s)).toBeUndefined();
  });
});

describe('the frame handed to the runtime', () => {
  /** A `<video>` and a `<canvas>` of the webview, as far as the frame needs them; the test plays their events. */
  function fakePage(duration: number) {
    const video = {
      duration, videoWidth: 1920, videoHeight: 1080, currentTime: 0, muted: false, playsInline: false, preload: '', crossOrigin: '',
      src: '', onerror: null as null | (() => void), onloadedmetadata: null as null | (() => void), onseeked: null as null | (() => void),
      removeAttribute: vi.fn(), load: vi.fn(),
    };
    const canvas = { width: 0, height: 0, getContext: () => ({ drawImage: vi.fn() }), toDataURL: () => 'data:image/jpeg;base64,/9j/AA' };
    vi.stubGlobal('document', { createElement: (tag: string) => (tag === 'video' ? video : canvas) });
    return video;
  }
  afterEach(() => vi.unstubAllGlobals());

  it('carries how long the video plays', async () => {
    const video = fakePage(61.5);
    const got = videoPoster('http://127.0.0.1/v.mp4');
    video.onloadedmetadata?.();
    video.onseeked?.();
    expect(await got).toEqual({ jpeg: '/9j/AA', width: 1920, height: 1080, duration_ms: 61_500 });
  });

  it('leaves it out when the webview does not know it', async () => {
    const video = fakePage(Infinity);
    const got = videoPoster('http://127.0.0.1/live');
    video.onloadedmetadata?.();
    video.onseeked?.();
    const poster = await got;
    expect(poster).toEqual({ jpeg: '/9j/AA', width: 1920, height: 1080 });
    expect(poster && 'duration_ms' in poster).toBe(false);
  });
});

describe('the order a frame is taken in', () => {
  /** A `<video>` whose events the test plays, with what was done to it in order: seeking starts when its time is set, as in an engine. */
  function engine(over: { duration?: number; currentTime?: number; startsSeek?: boolean } = {}) {
    const log: string[] = [];
    let time = over.currentTime ?? 0;
    const video = {
      duration: over.duration ?? 20, videoWidth: 1920, videoHeight: 1080, seeking: false, muted: false, playsInline: false, preload: '', crossOrigin: '',
      onerror: null as null | (() => void), onloadeddata: null as null | (() => void), onseeked: null as null | (() => void), onloadedmetadata: null as null | (() => void),
      get currentTime() { return time; },
      set currentTime(t: number) { log.push(`seek ${t}`); time = t; if (over.startsSeek !== false) video.seeking = true; },
      set src(v: string) { log.push(`src ${v}`); },
      removeAttribute: vi.fn((name: string) => log.push(`remove ${name}`)),
      load: vi.fn(() => log.push('load')),
    };
    const canvas = { width: 0, height: 0, getContext: () => ({ drawImage: () => log.push('draw') }), toDataURL: () => 'data:image/jpeg;base64,/9j/AA' };
    vi.stubGlobal('document', { createElement: (tag: string) => (tag === 'video' ? video : canvas) });
    const seeked = () => { video.seeking = false; video.onseeked?.(); };
    return { video, log, seeked };
  }
  afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });
  const frame = { jpeg: '/9j/AA', width: 1920, height: 1080, duration_ms: 20_000 };

  it('starts the loading by hand, seeks once a frame is there, draws once the seek ended, then lets the file go', async () => {
    const { video, log, seeked } = engine();
    const got = videoPoster('http://127.0.0.1/v.mp4');
    expect(log).toEqual(['src http://127.0.0.1/v.mp4', 'load']);
    expect(video.preload).toBe('auto');
    expect(video.crossOrigin).toBe('anonymous');
    video.onloadedmetadata?.();
    expect(log).toHaveLength(2);
    video.onloadeddata?.();
    expect(log.slice(2)).toEqual(['seek 1']);
    seeked();
    expect(await got).toEqual(frame);
    expect(log.slice(3)).toEqual(['draw', 'remove src', 'load']);
  });

  it('metadata without a frame until the time is out: nothing', async () => {
    vi.useFakeTimers();
    const { video, log } = engine();
    const got = videoPoster('http://127.0.0.1/v.mp4', 5000);
    video.onloadedmetadata?.();
    vi.advanceTimersByTime(5000);
    expect(await got).toBeNull();
    expect(log.filter((x) => x === 'draw' || x.startsWith('seek'))).toEqual([]);
    expect(video.removeAttribute).toHaveBeenCalledTimes(1);
  });

  it('a seek that never ends: nothing, at the time out', async () => {
    vi.useFakeTimers();
    const { video } = engine();
    const got = videoPoster('http://127.0.0.1/v.mp4', 5000);
    video.onloadeddata?.();
    vi.advanceTimersByTime(5000);
    expect(await got).toBeNull();
  });

  it('a file it cannot read: nothing, let go once, the cleaning tells nothing more', async () => {
    const { video, seeked } = engine();
    const got = videoPoster('http://127.0.0.1/v.mp4');
    const onerror = video.onerror;
    onerror?.();
    expect(await got).toBeNull();
    // What comes after (the error of the emptied element, a late seek) changes nothing.
    onerror?.();
    seeked();
    expect(video.removeAttribute).toHaveBeenCalledTimes(1);
    expect(video.load).toHaveBeenCalledTimes(2);
    expect(video.onerror).toBeNull();
  });

  it('the time already where it is taken: drawn at once, no seek waited for', async () => {
    const { video, log } = engine({ duration: 20, currentTime: 1 });
    const got = videoPoster('http://127.0.0.1/v.mp4');
    video.onloadeddata?.();
    expect(await got).toEqual(frame);
    expect(log.some((x) => x.startsWith('seek'))).toBe(false);
  });

  it('a seek the engine did not start (no `seeked` will come): drawn at once', async () => {
    const { video } = engine({ startsSeek: false });
    const got = videoPoster('http://127.0.0.1/v.mp4');
    video.onloadeddata?.();
    expect(await got).toEqual(frame);
  });

  it('a second `loadeddata` seeks nothing more, and the frame is drawn once', async () => {
    const { video, log, seeked } = engine();
    const got = videoPoster('http://127.0.0.1/v.mp4');
    video.onloadeddata?.();
    video.onloadeddata?.();
    seeked();
    seeked();
    await got;
    expect(log.filter((x) => x.startsWith('seek'))).toHaveLength(1);
    expect(log.filter((x) => x === 'draw')).toHaveLength(1);
    expect(video.removeAttribute).toHaveBeenCalledTimes(1);
  });
});

describe('a picked video and its frame in the composer', () => {
  // A video sent a moment after it was picked, before the webview drew its frame, went with no preview (seen on iOS:
  // the other side had an empty block): the composer holds the sending while the frame is taken, as while a file loads.
  it('holds the sending until the frame is there or the webview gives none', () => {
    expect(windowSource).toMatch(/const attached = \$derived\([^\n]*picked\.some\(\(p\) => !p\.file \|\| p\.framing\) \? 'loading' : 'ready'\)/);
    const marked = windowSource.indexOf('{ framing: true }');
    const taken = windowSource.indexOf('await videoPoster(frameUrl)');
    expect(marked).toBeGreaterThan(0);
    expect(taken).toBeGreaterThan(marked);
    // The mark goes whether a frame came or not: a video the webview draws none of is sent without one, not held for ever.
    expect(windowSource.slice(taken, taken + 400)).toMatch(/const \{ framing: _framing, \.\.\.rest \} = x;\s*return poster \? \{ \.\.\.rest,[^\n]*poster \} : rest;/);
  });
});
