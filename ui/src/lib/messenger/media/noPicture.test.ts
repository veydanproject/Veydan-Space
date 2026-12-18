// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it, vi } from 'vitest';
import { watchPicture, type Watched } from './noPicture';

/** A `<video>` as far as the watch reads it; `frames` says whether it has `requestVideoFrameCallback`. */
function video(frames: boolean) {
  const on = new Map<string, () => void>();
  let frame: (() => void) | null = null;
  const v = {
    videoWidth: 1920,
    videoHeight: 1080,
    currentTime: 0,
    webkitDecodedFrameCount: undefined as number | undefined,
    addEventListener: (type: string, fn: () => void) => on.set(type, fn),
    removeEventListener: (type: string) => on.delete(type),
    ...(frames
      ? {
          requestVideoFrameCallback: (cb: () => void) => { frame = cb; return 7; },
          cancelVideoFrameCallback: vi.fn(),
        }
      : {}),
  };
  return {
    v,
    fire: (type: string) => on.get(type)?.(),
    draw: () => frame?.(),
    listening: () => on.size,
  };
}

describe('watchPicture', () => {
  it('a video with no size is one without a picture', () => {
    const t = video(true);
    const blind = vi.fn();
    watchPicture(t.v as Watched, blind);
    t.v.videoWidth = 0;
    t.v.videoHeight = 0;
    t.fire('loadedmetadata');
    expect(blind).toHaveBeenCalledOnce();
  });

  it('a second played with no frame drawn: no picture, told once', () => {
    const t = video(true);
    const blind = vi.fn();
    watchPicture(t.v as Watched, blind);
    t.fire('loadedmetadata');
    t.v.currentTime = 0.5;
    t.fire('timeupdate');
    expect(blind).not.toHaveBeenCalled();
    t.v.currentTime = 1.2;
    t.fire('timeupdate');
    t.v.currentTime = 2;
    t.fire('timeupdate');
    expect(blind).toHaveBeenCalledOnce();
  });

  it('a frame drawn: the picture is there', () => {
    const t = video(true);
    const blind = vi.fn();
    watchPicture(t.v as Watched, blind);
    t.fire('loadedmetadata');
    t.draw();
    t.v.currentTime = 3;
    t.fire('timeupdate');
    expect(blind).not.toHaveBeenCalled();
  });

  it('without frame callbacks the count of decoded frames decides', () => {
    const none = video(false);
    const blind = vi.fn();
    watchPicture(none.v as Watched, blind);
    none.v.webkitDecodedFrameCount = 0;
    none.v.currentTime = 1.5;
    none.fire('timeupdate');
    expect(blind).toHaveBeenCalledOnce();

    const some = video(false);
    const fine = vi.fn();
    watchPicture(some.v as Watched, fine);
    some.v.webkitDecodedFrameCount = 30;
    some.v.currentTime = 1.5;
    some.fire('timeupdate');
    // An engine that counts nothing says nothing either.
    const unknown = video(false);
    watchPicture(unknown.v as Watched, fine);
    unknown.v.currentTime = 1.5;
    unknown.fire('timeupdate');
    expect(fine).not.toHaveBeenCalled();
  });

  it('the stop lets go of the video', () => {
    const t = video(true);
    const stop = watchPicture(t.v as Watched, vi.fn());
    expect(t.listening()).toBe(2);
    stop();
    expect(t.listening()).toBe(0);
    expect(t.v.cancelVideoFrameCallback).toHaveBeenCalledWith(7);
  });
});
