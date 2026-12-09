// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/**
 * The list of the devices of the vault (decision D31, platform-spec 9.8): who is in it, whether each holds the
 * protection key, and «Удалить» for the ones that hold nothing. Pure logic of the list; the screen is
 * `DeviceList.svelte`.
 */

import type { StorageDevice } from '$lib/core/api';
import type { TranslationKey } from '$lib/core/i18n';
import { ERR_SYNC_RUNNING } from '$lib/core/join-error';

/** Where this device is confirmed: it is the new one of the link flow. */
export const CONFIRM_THIS_HREF = '/cloud/link';
/** Where another device is confirmed: from here, the one that holds the key, the account is handed over. */
export const CONFIRM_OTHER_HREF = '/cloud/add-device';
/** Where the key is made anew and the vault re-created (the settings of sync of the page of the account). */
export const CUT_OFF_HREF = '/cloud?section=sync';

export type DeviceRowKind = 'device' | 'former' | 'carried';

export interface DeviceRow {
  device: StorageDevice;
  kind: DeviceRowKind;
}

/**
 * What the list shows: a device forgotten (and silent since) is hidden; the log a re-creation made up for the rows
 * of devices that did not come back is data, not a device; an id this install wrote under before is the earlier
 * record of this device. This device first, then the others, the earlier records, the carried data.
 */
export function deviceRows(list: StorageDevice[] | null | undefined): DeviceRow[] {
  const rows: DeviceRow[] = [];
  for (const device of list ?? []) {
    if (device.forgotten) continue;
    rows.push({ device, kind: device.carried ? 'carried' : device.former_own ? 'former' : 'device' });
  }
  const order: Record<DeviceRowKind, number> = { device: 0, former: 1, carried: 2 };
  return rows
    .map((r, i) => ({ r, i }))
    .sort((a, b) => Number(b.r.device.own) - Number(a.r.device.own) || order[a.r.kind] - order[b.r.kind] || a.i - b.i)
    .map((x) => x.r);
}

/** The chip of a device: its words and its tone. An older host that sends no `key` is «unknown». */
export function keyChip(d: StorageDevice): { key: TranslationKey; tone: 'ok' | 'warn' | 'muted' } {
  switch (d.key) {
    case 'confirmed':
      return { key: 'settings_sync_dev_key_confirmed', tone: 'ok' };
    case 'unconfirmed':
      return { key: 'settings_sync_dev_key_unconfirmed', tone: 'warn' };
    default:
      return { key: 'settings_sync_dev_key_unknown', tone: 'muted' };
  }
}

/** The last sign of life: the last write by the clock of the server, else its card by its own clock, else none (unix seconds). */
export function lastActive(d: StorageDevice): number | null {
  if (d.last_write_at && d.last_write_at > 0) return d.last_write_at;
  if (d.card_at && d.card_at > 0) return d.card_at;
  return null;
}

/** How many devices the vault has: the rows that are devices (not forgotten ones, carried data or earlier records of this one). */
export function deviceCount(list: StorageDevice[] | null | undefined): number {
  return deviceRows(list).filter((r) => r.kind === 'device').length;
}

/** The first eight characters of the id, which a device without a name is called by. */
export const shortId = (id: string): string => id.slice(0, 8);

/** «Удалить» is offered on every device but this one, and not where the key is held (removing it would cut nothing) nor on carried data. */
export function canRemove(r: DeviceRow): boolean {
  return !r.device.own && r.kind !== 'carried' && r.device.key !== 'confirmed';
}

/** «Holds the key: removing it would cut nothing» is said instead of the button. */
export function holdsKey(r: DeviceRow): boolean {
  return !r.device.own && r.kind !== 'carried' && r.device.key === 'confirmed';
}

/** «Подтвердить» is offered on a device that is not confirmed; where it leads depends on whether it is this one. */
export function confirmHref(r: DeviceRow): string | null {
  if (r.kind !== 'device' || r.device.key !== 'unconfirmed') return null;
  return r.device.own ? CONFIRM_THIS_HREF : CONFIRM_OTHER_HREF;
}

const REFUSALS: Record<string, TranslationKey> = {
  device_forget_unconfirmed: 'settings_sync_dev_err_unconfirmed',
  device_own: 'settings_sync_dev_err_own',
  device_not_listed: 'settings_sync_dev_err_not_listed',
  device_confirmed: 'settings_sync_dev_err_confirmed',
  sync_not_joined: 'settings_sync_dev_err_not_joined',
  vault_unreachable: 'settings_sync_dev_err_unreachable',
  update_required: 'settings_sync_dev_err_update',
};

/**
 * The sentence of a refused `sync_device_forget`: its word arrives as the code or as the text of the error
 * (`other`); a busy cycle has its own text. A word nobody wrote a sentence for gets the general one, never the
 * developer's text.
 */
export function forgetRefusalKey(e: unknown): TranslationKey {
  const o = e != null && typeof e === 'object' ? (e as { code?: unknown; message?: unknown }) : {};
  const message = typeof e === 'string' ? e : typeof o.message === 'string' ? o.message : '';
  if (message.includes(ERR_SYNC_RUNNING)) return 'settings_sync_busy';
  for (const word of [typeof o.code === 'string' ? o.code : '', message.trim()]) {
    if (word && REFUSALS[word]) return REFUSALS[word];
  }
  return 'settings_sync_dev_err_other';
}
