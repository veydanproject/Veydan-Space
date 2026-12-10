// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// When the session of the account comes up, and what the page reads again then (F14, F15 of the QA of 2026-12-10).
// The runtime starts the session on a read of the status (`messenger_status` refreshes the signer), and what needs a
// session answers nothing without one: my own profile (`my_profile` is none), the protection. A page that read them
// before — behind the lock, or in the moment between the key coming and the session starting — kept «no name» and
// «unlock the app» until something else read them again.

import type { MessengerStatus } from './api';

/** The session is up in `now` and was not in `before`: what was read without it is read again. */
export function sessionCameUp(before: MessengerStatus | null, now: MessengerStatus | null): boolean {
  return !!now?.runtime?.session_active && !before?.runtime?.session_active;
}

/** The store of secrets is open by this status. */
export function unlockedIn(s: MessengerStatus | null | undefined): boolean {
  return !!s?.runtime?.secrets_unlocked;
}

const pause = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/**
 * Reads until `done` says the answer is the one waited for, `tries` times at most with `gapMs` between: the last answer
 * read (the one that was waited for, or the last of all), or `null` when no read answered. A read that fails is tried
 * again as one that did not satisfy.
 */
export async function readUntil<T>(
  read: () => Promise<T>,
  done: (value: T) => boolean,
  tries: number,
  gapMs: number,
  wait: (ms: number) => Promise<void> = pause,
): Promise<T | null> {
  let last: T | null = null;
  for (let i = 0; i < tries; i++) {
    try {
      last = await read();
      if (done(last)) return last;
    } catch { /* asked again */ }
    if (i + 1 < tries) await wait(gapMs);
  }
  return last;
}
