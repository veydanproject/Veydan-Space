// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The first screen waits for what the modules hold (the list of chats), so the
// phone's splash gives way to the screen whole; never longer than its limit.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { firstScreenSettled, holdFirstScreen, resetFirstScreen } from './firstScreen';

const later = <T = void>() => {
  let done!: (v: T) => void;
  let fail!: (e: unknown) => void;
  const promise = new Promise<T>((ok, no) => { done = ok; fail = no; });
  return { promise, done, fail };
};

beforeEach(() => { resetFirstScreen(); vi.useFakeTimers(); });
afterEach(() => vi.useRealTimers());

describe('the first screen', () => {
  it('is ready at once when nothing is held', async () => {
    let ready = false;
    void firstScreenSettled(1000).then(() => (ready = true));
    await vi.advanceTimersByTimeAsync(0);
    expect(ready).toBe(true);
  });

  it('waits for what is held, a failure too', async () => {
    const list = later();
    const other = later();
    holdFirstScreen(list.promise);
    holdFirstScreen(other.promise);
    let ready = false;
    void firstScreenSettled(1000).then(() => (ready = true));
    list.done();
    await vi.advanceTimersByTimeAsync(10);
    expect(ready).toBe(false);
    other.fail(new Error('locked'));
    await vi.advanceTimersByTimeAsync(0);
    expect(ready).toBe(true);
  });

  it('takes what is held while it waits', async () => {
    const first = later();
    const second = later();
    holdFirstScreen(first.promise);
    let ready = false;
    void firstScreenSettled(1000).then(() => (ready = true));
    holdFirstScreen(second.promise);
    first.done();
    await vi.advanceTimersByTimeAsync(10);
    expect(ready).toBe(false);
    second.done();
    await vi.advanceTimersByTimeAsync(0);
    expect(ready).toBe(true);
  });

  it('does not wait longer than its limit', async () => {
    holdFirstScreen(new Promise(() => {}));
    let ready = false;
    void firstScreenSettled(1000).then(() => (ready = true));
    await vi.advanceTimersByTimeAsync(999);
    expect(ready).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(ready).toBe(true);
  });

  it('holds nothing once shown', async () => {
    await firstScreenSettled(1000);
    holdFirstScreen(new Promise(() => {}));
    let ready = false;
    void firstScreenSettled(1000).then(() => (ready = true));
    await vi.advanceTimersByTimeAsync(0);
    expect(ready).toBe(true);
  });

});
