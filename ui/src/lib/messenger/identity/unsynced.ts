// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The removal of the key first lets the account sync what changed on this device into its vault of Veydan
// Cloud (platform-spec 9.9). A removal whose last sync did not end is refused with this word and why, and the
// person chooses: sync again and remove the key when it ends, or remove the key all the same (`force`). An
// account with no account of Veydan Cloud has nothing to sync: its removal is not refused.
//
// A device whose sync is off, or never went, has no last sync to run: what it holds of the account is in no
// vault, and another key signing here erases it all the same (D5). The panel of the removal says so before the
// key goes, with what it is (`localNotice`; QA 2026-12-10 round 3, F-2).

import { messengerApi, type UnsyncedCounts } from '../api';
import type { TranslationKey } from '$lib/core/i18n';

/** Mirrors `WORD_UNSYNCED` in crates/sync-host/src/switch.rs: it heads the text of the refusal (`other`). */
export const UNSYNCED = 'sync_account_unsynced';

/** Mirrors `EVENT_PROGRESS` in crates/sync-host/src/lib.rs: the progress of a cycle of sync. */
export const SYNC_PROGRESS = 'sync://progress';

function text(e: unknown): string {
  if (typeof e === 'string') return e;
  if (e == null || typeof e !== 'object') return '';
  const { message } = e as { message?: unknown };
  return typeof message === 'string' ? message : '';
}

/** Whether `e`, a refusal of `messenger_identity_delete`, is that the last sync of the account did not end. */
export function isUnsynced(e: unknown): boolean {
  if (e != null && typeof e === 'object' && (e as { code?: unknown }).code === UNSYNCED) return true;
  return text(e).startsWith(UNSYNCED);
}

/**
 * Why the last sync did not end, in words — never the text of the refusal. It did not finish in time (a cycle
 * ran long, or another held the slot: `final_sync` of crates/sync-host/src/switch.rs); Veydan Cloud did not
 * answer (`storage: `); else the words the sync screen has for the same answer of the storage (`lastErrorKey`
 * of the core's join-error.ts, whose texts of crates/sync these mirror): no account, the plan ran out, the pool
 * is full, the lock is closed, access refused, the vault no longer there; anything else: the sync did not end.
 */
export function unsyncedCause(e: unknown): TranslationKey {
  const why = text(e).replace(new RegExp(`^${UNSYNCED}:\\s*`), '');
  if (/a sync is running|did not end in time|already running/.test(why)) return 'msg_id_delete_unsynced_slow';
  if (/\bno_account\b/.test(why)) return 'settings_sync_err_no_account';
  if (/\bread_only\b/.test(why)) return 'settings_sync_err_read_only';
  if (/\bquota: the pool\b/.test(why)) return 'settings_sync_err_full';
  if (/\bauth: locked\b/.test(why)) return 'settings_sync_err_locked';
  if (/no vault in this storage|vault id mismatch/.test(why)) return 'settings_sync_no_vault';
  if (/\bauth: messenger_stopped\b|\bdisk: /.test(why)) return 'settings_sync_err_other';
  if (/\bauth: /.test(why)) return 'settings_sync_err_denied';
  if (/\bstorage: /.test(why)) return 'msg_id_delete_unsynced_offline';
  return 'settings_sync_err_other';
}

/**
 * Follows the cycles of sync while the last one before the removal runs: `on` gets the percent of the cycle that
 * runs, or null once it ended or failed. Returns the way to stop.
 */
export async function followSyncProgress(on: (percent: number | null) => void): Promise<() => void> {
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return () => {};
  const { listen } = await import('@tauri-apps/api/event');
  return listen<{ phase: string; percent: number }>(SYNC_PROGRESS, (e) => {
    const { phase, percent } = e.payload;
    on(phase === 'done' || phase === 'error' ? null : percent);
  });
}

/**
 * What the panel names of what no vault holds, by the entities of `sync_unsynced_counts`: the notes (crates/notes),
 * the passwords and the 2FA codes (crates/pass), in this order. The other rows of a device (its settings, the key of
 * the lock, a workspace made at the first start) are no work of the person's to name.
 */
const NAMED: readonly (readonly [string, TranslationKey])[] = [
  ['note', 'msg_id_local_notes'],
  ['password', 'msg_id_local_passwords'],
  ['totp', 'msg_id_local_codes'],
];

/** One thing the notice names: its words and how many. */
export interface LocalPart {
  key: TranslationKey;
  n: number;
}

/**
 * What the panel of the removal says of the data of this account no vault holds (F-2): its parts, or null where
 * there is nothing to say. Said only where another key erases it (`erases`: the backend `cloud`, sync on or off)
 * and no last sync carries it first (`last_sync`: with one, what does not reach the vault is told after it, by the
 * refusal `UNSYNCED`), and only for what the person made: notes, passwords, 2FA codes.
 */
export function localNotice(c: UnsyncedCounts | null | undefined): LocalPart[] | null {
  if (!c || !c.erases || c.last_sync) return null;
  const parts = NAMED.map(([entity, key]) => ({ key, n: c.items?.[entity] ?? 0 })).filter((p) => p.n > 0);
  return parts.length ? parts : null;
}

/** The counts of this device, or null where they cannot be read (a product without sync, a browser). */
export async function readUnsynced(): Promise<UnsyncedCounts | null> {
  try {
    return (await messengerApi.identity.unsynced()) ?? null;
  } catch {
    return null;
  }
}

/** The parts as one list in the way of the language («notes: 3, passwords: 5 and 2FA codes: 2»). */
export function listOf(parts: string[], tag: string): string {
  try {
    return new Intl.ListFormat(tag, { type: 'conjunction' }).format(parts);
  } catch {
    return parts.join(', ');
  }
}
