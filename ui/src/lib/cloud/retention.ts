// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// How long Veydan Cloud keeps the files of the chats an account sent: what
// the card of the choice shows and does. Pure: the card and the tests read
// these.

import type { CloudRetention } from '$lib/cloud/api';
import type { ShownAccount } from '$lib/cloud/account';

/** Every period any plan may offer, in days. */
export const ALL_STEPS = [3, 7, 14, 30, 90, 180, 365, 730, 1095] as const;

/** A period of the choice: available, or above the cap of the plan (the way to a larger plan). */
export interface RetentionOption {
  days: number;
  locked: boolean;
  /** The period of the plan: it carries the mark «по тарифу». */
  planDefault: boolean;
}

/** The words of a period: the key of the string and its parameters. */
export interface PeriodLabel {
  key: 'cloud_retention_days' | 'cloud_retention_year_1' | 'cloud_retention_year_2' | 'cloud_retention_year_3';
  params: { n: string };
  /** The key is a count with plural forms (`_one`, `_few`): picked by `countKey` with the days. */
  plural: boolean;
}

/** The label of a period: whole years for 365, 730 and 1095 days, else the days. */
export function periodLabel(days: number): PeriodLabel {
  const params = { n: String(days) };
  if (days === 365) return { key: 'cloud_retention_year_1', params, plural: false };
  if (days === 730) return { key: 'cloud_retention_year_2', params, plural: false };
  if (days === 1095) return { key: 'cloud_retention_year_3', params, plural: false };
  return { key: 'cloud_retention_days', params, plural: true };
}

/** The periods to show: the account's steps, then the steps of the full list above its cap as locked. */
export function optionsOf(r: CloudRetention): RetentionOption[] {
  const open = [...new Set(r.steps)].sort((a, b) => a - b);
  const locked = ALL_STEPS.filter((d) => d > r.max && !open.includes(d));
  return [
    ...open.map((days) => ({ days, locked: false, planDefault: days === r.plan_days })),
    ...locked.map((days) => ({ days, locked: true, planDefault: false })),
  ];
}

/** Whether a period is shorter than the one in force: the files nobody downloaded since go. */
export function isShorter(current: number, next: number): boolean {
  return next < current;
}

/** Whether the card is shown at all: the server told the choice, and there is something to choose or to aim for. */
export function cardShown(account: ShownAccount | null): boolean {
  const r = account?.retention;
  if (!r) return false;
  return optionsOf(r).length > 1;
}

/** A suspended account sees the card, and cannot change it. */
export function cardDisabled(account: ShownAccount | null): boolean {
  return account?.state === 'suspended';
}

/**
 * The free plan's period, in days: below it a choice applies only to files sent after it, from
 * an updated app; files already on the servers stay by these days. The same number as
 * `FREE_MEDIA_RETENTION_DAYS` in crates/shell/src/seams.rs.
 */
export const FREE_RETENTION_DAYS = 14;

/** Which confirmation a change needs: none, the deletion of files nobody downloaded, or the one below the free period. */
export type Confirmation = 'none' | 'delete' | 'below';

/**
 * The confirmation a change from `current` to `next` days asks for. Any shorter period asks:
 * files sent while a period below the free one was chosen follow the account's current period,
 * so even 7 -> 3 deletes files. A longer or equal one is saved at once.
 */
export function confirmationFor(current: number, next: number): Confirmation {
  if (next >= current) return 'none';
  return next >= FREE_RETENTION_DAYS ? 'delete' : 'below';
}

/** The words said after a save: a longer period, a shorter one that deletes, or one below the free period. */
export type SavedKind = 'longer' | 'shorter' | 'below';

/** Whether a period in force is below the free one: the card says what it applies to. */
export const isBelowFree = (days: number) => days < FREE_RETENTION_DAYS;

/** What a press on a period asks of the server. */
export type RetentionChange =
  | { kind: 'none' }
  | { kind: 'set'; days: number; confirm: Confirmation; saved: SavedKind }
  | { kind: 'reset'; days: number; confirm: Confirmation; saved: SavedKind };

function change(kind: 'set' | 'reset', current: number, days: number): RetentionChange {
  const saved: SavedKind = days >= current ? 'longer' : days < FREE_RETENTION_DAYS ? 'below' : 'shorter';
  return { kind, days, confirm: confirmationFor(current, days), saved };
}

/**
 * What choosing `days` does: nothing for the period in force (and for the plan's when no choice
 * is stored); the plan's period with a choice stored is a reset, any other a set.
 */
export function changeFor(r: CloudRetention, days: number): RetentionChange {
  if (days === r.plan_days && r.chosen !== null) return change('reset', r.days, days);
  if (days === r.days) return { kind: 'none' };
  return change('set', r.days, days);
}
