// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A list read again keeps the objects of what did not change, so the screen
// draws again only what did (a window of 500 messages read after every
// tick of a burst drew 500 bubbles each time). The items are plain data of
// the runtime: two are the same when their JSON is; any field that differs
// makes the item new, so nothing changed is ever missed.

/** Whether `a` and `b` hold the same data. */
export function same(a: unknown, b: unknown): boolean {
  return a === b || JSON.stringify(a) === JSON.stringify(b);
}

/**
 * `next` with the item of `prev` in place of every item of the same id and
 * the same data; `prev` itself when nothing differs (same items, same order).
 */
export function keepUnchanged<T extends { id: string }>(prev: T[], next: T[]): T[] {
  if (prev.length === 0) return next;
  const byId = new Map<string, T>();
  for (const x of prev) byId.set(x.id, x);
  let all = prev.length === next.length;
  const out = next.map((x, i) => {
    const o = byId.get(x.id);
    const kept = o !== undefined && same(o, x) ? o : x;
    if (kept !== prev[i]) all = false;
    return kept;
  });
  return all ? prev : out;
}
