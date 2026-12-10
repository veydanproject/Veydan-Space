// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import type { AppError } from '$lib/core/types';
import type { TranslationKey } from '$lib/core/i18n';
import { cloudNotReady, vaultWord } from '$lib/core/sync/cloud';

/**
 * Mirrors `ERR_JOIN_OWN_LOCK` in crates/lock/src/vault.rs. The refusal has no
 * code of its own: it arrives as `other` with exactly this text.
 */
export const ERR_JOIN_OWN_LOCK =
  'Passwords or messenger keys on this device are behind the lock it has now: one set here, or that of a vault it was connected to before. Turn the lock off on this device, then connect to the vault again.';

/**
 * Mirror `ERR_NO_ATOMIC_MOVE` and `ERR_NO_CONDITIONAL_PUT` in
 * crates/sync/src/storage.rs: a storage that cannot make a write atomic or
 * conditional is refused. They arrive inside a longer text (`storage: …`),
 * from a command or as the last error of the cycle.
 */
export const ERR_NO_ATOMIC_MOVE = 'storage does not support atomic writes (MOVE)';
export const ERR_NO_CONDITIONAL_PUT = 'storage does not support conditional writes (If-None-Match)';

/**
 * Mirrors `ERR_VAULT_UNREAD` in crates/sync-host/src/join.rs: a join reads the
 * whole vault and is refused while it is not all there yet. The cause follows
 * the text.
 */
export const ERR_VAULT_UNREAD = 'the vault could not be read in full, try again later';

/** Mirrors `ERR_SYNC_RUNNING` in crates/sync-host/src/join.rs: a join, a create or a leave while a cycle runs. */
export const ERR_SYNC_RUNNING = 'a sync is running: wait until it ends, then try again';

/**
 * Mirrors `NO_HOST_ANSWERED` in crates/sync/src/storage_cloud.rs: every host
 * of Veydan Cloud failed on the way (the network, DNS, TLS, a host down).
 * The addresses of the hosts follow it in the text, never shown.
 */
export const ERR_NO_HOST_ANSWERED = 'no host of Veydan Cloud answered';

/** The words of the seams for Veydan Cloud not reached on the way (`OFFLINE_CODES` of the module cloud). */
const NOT_REACHED_CODES: readonly string[] = ['no_host', 'transport'];

/**
 * Whether an error says Veydan Cloud was not reached on the way — a command
 * of the module (`no_host`, `transport`) or of sync (`storage: get: no host
 * of Veydan Cloud answered (…)`): nothing was refused, and the same step goes
 * again once the device is online (QA 2026-12-10, R2).
 */
export function cloudUnreached(e: unknown): boolean {
  if (e == null) return false;
  if (typeof e === 'string') return e.includes(ERR_NO_HOST_ANSWERED);
  if (typeof e !== 'object') return false;
  const { code, message } = e as { code?: unknown; message?: unknown };
  if (typeof code === 'string' && NOT_REACHED_CODES.includes(code)) return true;
  return typeof message === 'string' && message.includes(ERR_NO_HOST_ANSWERED);
}

/**
 * Mirrors `SyncError::NoVault` in crates/sync/src/lib.rs: the storage holds
 * no vault. On a joined device it is the storage that changed under it — the
 * account of Veydan Cloud is another one now, the folder was emptied — and
 * the way out is the vault of that storage (`api.sync.changeStorage`).
 */
export const ERR_NO_VAULT = 'no vault in this storage';

/** Whether an error of a command, or the last error of the cycle, is `ERR_NO_VAULT`. */
export function isNoVault(e: unknown): boolean {
  const message = typeof e === 'string' ? e : e != null && typeof e === 'object' ? (e as AppError).message : null;
  return typeof message === 'string' && message.includes(ERR_NO_VAULT);
}

/**
 * Mirrors `SyncError::VaultMismatch` in crates/sync/src/lib.rs: the storage
 * holds another vault than the one of this device. The way out is that of
 * `ERR_NO_VAULT`: the vault of that storage.
 */
export const ERR_VAULT_MISMATCH = 'vault id mismatch';

/** Whether the last error of the cycle says the storage no longer holds the vault of this device: none there, or another one. */
export function isVaultGone(message: string | null | undefined): boolean {
  return !!message && (isNoVault(message) || message.includes(ERR_VAULT_MISMATCH));
}

/** User-facing text for a storage the sync refuses, or null when the message is not one. */
export function storageErrorKey(message: string | null | undefined): TranslationKey | null {
  if (!message) return null;
  if (message.includes(ERR_NO_ATOMIC_MOVE)) return 'settings_sync_storage_no_move';
  if (message.includes(ERR_NO_CONDITIONAL_PUT)) return 'settings_sync_storage_no_conditional';
  return null;
}

/**
 * User-facing text for an answer of the storage — a refusal, or none — or
 * null when the message is not one. The refusals of Veydan Cloud carry their
 * code (spec/vstore.md §2): `no_account` (`STEP_NO_ACCOUNT` in
 * crates/sync-host/src/switch.rs: the key has no account there), `read_only`
 * (the plan ran out). `SyncError` of crates/sync/src/lib.rs heads the rest:
 * `quota: ` (the pool is full), `auth: ` (credentials refused; `auth: locked`
 * and `auth: messenger_stopped` are the app, not the storage: the lock is
 * closed, the messenger has not started), `disk: ` (this device), `storage: `
 * (no answer, or one the cycle cannot use).
 */
export function storageAnswerKey(e: unknown): TranslationKey | null {
  const message = typeof e === 'string' ? e : e != null && typeof e === 'object' ? (e as AppError).message : null;
  if (typeof message !== 'string' || !message) return null;
  if (/\bno_account\b/.test(message)) return 'settings_sync_err_no_account';
  if (/\bread_only\b/.test(message)) return 'settings_sync_err_read_only';
  if (/\bquota: the pool\b/.test(message)) return 'settings_sync_err_full';
  if (/\bauth: locked\b/.test(message)) return 'settings_sync_err_locked';
  if (/\bauth: messenger_stopped\b/.test(message) || /\bdisk: /.test(message)) return null;
  if (/\bauth: /.test(message)) return 'settings_sync_err_denied';
  if (/\bstorage: /.test(message)) return 'settings_sync_err_unreachable';
  return null;
}

/**
 * Mirror `WORD_SWITCH_WAITS` and `WAITS_LOCKED` in crates/sync-host/src/switch.rs:
 * the change of account on this device waits (platform-spec 9.9). The reason
 * follows the word: `in_use` — browser profiles of the account before run —,
 * `locked` — its lock is closed and goes once the app is unlocked.
 */
export const SWITCH_WAITS = 'sync_account_switch_waits';
export const SWITCH_WAITS_LOCKED = `${SWITCH_WAITS}: locked`;

/** The words of a change of account that waits, or null when the message is not one. */
export function switchWaitsKey(message: string | null | undefined): TranslationKey | null {
  if (!message?.includes(SWITCH_WAITS)) return null;
  return message.includes(SWITCH_WAITS_LOCKED) ? 'settings_sync_err_locked' : 'settings_sync_switch_waits';
}

/**
 * The last error of the cycle in words — never its own text, which the
 * journal of sync keeps: a change of account that waits, the storage no
 * longer holds the vault, a storage the sync refuses, an answer of the
 * storage, else that the sync did not finish. A refusal of the vault of
 * Veydan Cloud (`vaultWord`) is the module's to word, before this.
 */
export function lastErrorKey(message: string): TranslationKey {
  const waits = switchWaitsKey(message);
  if (waits) return waits;
  if (isVaultGone(message)) return 'settings_sync_no_vault';
  if (message.includes(ERR_VAULT_UNREAD)) return 'settings_sync_join_unread';
  return storageErrorKey(message) ?? storageAnswerKey(message) ?? 'settings_sync_err_other';
}

/** User-facing text for a refused vault join, or null when it is not one. */
export function joinErrorKey(e: unknown): TranslationKey | null {
  if (e == null || typeof e !== 'object') return null;
  const { code, message } = e as AppError;
  if (code === 'other' && message === ERR_JOIN_OWN_LOCK) return 'settings_sync_join_own_lock';
  // A refusal of the vault of Veydan Cloud (`vault_downgraded`, `vault_needs_confirm`, …): the sentence of the module.
  const word = vaultWord(e);
  if (word) return word.key;
  // The storage of Veydan Cloud does not know the account yet: the words of the wait, not of the host.
  if (cloudNotReady(e)) return 'settings_sync_cloud_not_ready';
  // No host of Veydan Cloud answered on the way: said in words, never the addresses of the hosts (R2).
  if (cloudUnreached(e)) return 'settings_sync_cloud_unreached';
  // A restore of Veydan Cloud carries these refusals as errors of the storage (`CloudError`).
  const ours = code === 'other' || (code as string) === 'storage';
  if (ours && message?.startsWith(ERR_VAULT_UNREAD)) return 'settings_sync_join_unread';
  if (ours && message === ERR_SYNC_RUNNING) return 'settings_sync_busy';
  if (code === 'other') return storageErrorKey(message);
  return null;
}

/**
 * A failed join in words where the person is shown one without a page of
 * its own to read more on (the step of sync of the first start): the
 * refusal, an answer of the storage, else the general sentence — never the
 * text of the error, which may carry the addresses of the hosts (QA
 * 2026-12-10, R2).
 */
export function joinFailureKey(e: unknown): TranslationKey {
  return joinErrorKey(e) ?? storageAnswerKey(e) ?? 'settings_sync_dev_err_other';
}
