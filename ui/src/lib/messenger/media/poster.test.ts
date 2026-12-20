// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { afterEach, describe, expect, it, vi } from 'vitest';
import { durationMs, frameTime, posterUrl, videoPoster } from './poster';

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
