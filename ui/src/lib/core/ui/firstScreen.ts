// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The first screen of the app. The phone's window keeps the splash until the
// page says its screen is there (`pageShown` of the bridge, ./chrome);
// a module still reading what that screen shows (the messenger: the list of
// chats) holds it, so the splash gives way to the screen whole, not to an
// empty shell that fills before the eyes. Never for long: `FIRST_SCREEN_MAX_MS`.

/** The longest the first screen waits for what the modules hold, after the shell is in place. */
export const FIRST_SCREEN_MAX_MS = 1000;

const pending = new Set<Promise<void>>();
let shown = false;

/** The first screen waits for `work` (its failure too); once the screen is shown, nothing. */
export function holdFirstScreen(work: Promise<unknown>): void {
  if (shown) return;
  const held: Promise<void> = work.then(
    () => {},
    () => {},
  );
  pending.add(held);
  void held.then(() => pending.delete(held));
}

/**
 * Resolves when what is held (by now and while it waits) is done, or after `maxMs`;
 * from then on nothing is held.
 */
export async function firstScreenSettled(maxMs = FIRST_SCREEN_MAX_MS): Promise<void> {
  const deadline = Date.now() + maxMs;
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    while (pending.size && !shown) {
      const left = deadline - Date.now();
      if (left <= 0) break;
      await Promise.race([Promise.all([...pending]), new Promise<void>((done) => (timer = setTimeout(done, left)))]);
      clearTimeout(timer);
    }
  } finally {
    clearTimeout(timer);
    shown = true;
    pending.clear();
  }
}

/** For tests: as at the start of the page. */
export function resetFirstScreen(): void {
  shown = false;
  pending.clear();
}
