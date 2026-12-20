// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A send asked for while what is attached still loads (a picked file being
// read, a video's frame being taken): the press is kept and goes once that
// is over. Dropped, it left a tap a moment after a pick with no answer.

/** What the composer holds: nothing, files still loading, files ready to go. */
export type Attached = 'loading' | 'ready' | null;

/** What a press on Send does: `blocked` — the composer takes no send at all (disabled, a text too long). */
export function pressed(attached: Attached, blocked: boolean): 'wait' | 'send' {
  return !blocked && attached === 'loading' ? 'wait' : 'send';
}

/**
 * What a kept press does as the attached changes: it waits on, goes with
 * what loaded, or is dropped when the tray emptied meanwhile (a tile taken
 * out, a file refused, another chat) — the words alone were not what the
 * user sent.
 */
export function kept(attached: Attached): 'wait' | 'send' | 'drop' {
  return attached === 'loading' ? 'wait' : attached === 'ready' ? 'send' : 'drop';
}
