// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The ways of «Confirm this device» (PqConfirm.svelte), in the order the screen shows them.

/**
 * `device`: linked from another device (/cloud/link); `line`: the key backup; `words`: the 12 words of Veydan Cloud;
 * `anew`: the key made anew, for the person who has neither another device nor a copy (task 4 of the review of
 * 2026-12-12).
 */
export type ConfirmWay = 'device' | 'line' | 'words' | 'anew';

export interface ConfirmWhere {
  /** The servers in use are the user's own: linking, which goes over the servers of Veydan only, is refused there. */
  ownServers: boolean;
  /** The account has Veydan Cloud: the 12 words may carry the key. */
  cloud: boolean;
  /** The key kept here does not read: the reset has its own block, with its own words, in place of the fourth way. */
  unreadable: boolean;
}

/**
 * The ways that can work here, and only those (task 10): with the user's own servers no link is offered and the key
 * backup stands first. The key made anew comes last, after every way that keeps the key of now.
 */
export function confirmWays(where: ConfirmWhere): ConfirmWay[] {
  const ways: ConfirmWay[] = [];
  if (!where.ownServers) ways.push('device');
  ways.push('line');
  if (where.cloud) ways.push('words');
  if (!where.unreadable) ways.push('anew');
  return ways;
}
