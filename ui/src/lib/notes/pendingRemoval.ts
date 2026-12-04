// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A file of a note that is no longer in its text waits for removal; the panel says when.

const DAY_MS = 86_400_000;

export interface RemovalLeft {
  /** Less than a day is left: the line says "today". */
  today: boolean;
  /** Whole days, rounded up, never below 0; 0 only when `today`. */
  days: number;
}

/** What is left of the wait for a file removed at `atMs`; a time in the past counts as today. */
export function removalLeft(atMs: number, nowMs: number): RemovalLeft {
  const left = Math.max(0, atMs - nowMs);
  if (left < DAY_MS) return { today: true, days: 0 };
  return { today: false, days: Math.ceil(left / DAY_MS) };
}
