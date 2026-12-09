// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import type { AppError } from '$lib/core/types';
import type { TranslationKey } from '$lib/core/i18n';

// Not `hasErrorCode` of utils: `formatError` there reads this file.
const hasErrorCode = (e: unknown, code: AppError['code']): boolean =>
  e != null && typeof e === 'object' && (e as AppError).code === code;

/**
 * Mirrors `ERR_NOT_MISMATCH` of crates/lock/src/vault.rs: a reset of the vault was asked while the lock opens
 * it (it opened while the person confirmed), and nothing was removed. The refusal has no code of its own: it
 * comes as `other` with this text.
 */
export const ERR_NOT_MISMATCH = 'The lock opens the vault, so it is not reset; nothing was removed';
/**
 * Mirrors `ERR_NO_VAULT` of crates/lock/src/vault.rs: a reset of the vault was asked of a device with no key row
 * (it went while the person confirmed), and nothing was removed. As `other` with this text.
 */
export const ERR_NO_VAULT = 'This device has no key row of the vault, so there is nothing to reset; nothing was removed';
/**
 * Mirrors `ERR_KEYS_CHANGED` of crates/lock/src/vault.rs: the key row or the replaced keys changed between the
 * judgement of a reset or a give-up and its write (a row came by sync: another lock, another wrap, a recovery key
 * set since), and nothing was removed. Asked again, the call judges the row as it is now. As `other` with this text.
 */
export const ERR_KEYS_CHANGED = 'the keys of the vault changed in the meantime; try again';

/** User-facing text for a password-vault error, or null when it is not one. */
export function passwordErrorKey(e: unknown): TranslationKey | null {
  if (hasErrorCode(e, 'vault_locked')) return 'pw_err_locked';
  if (hasErrorCode(e, 'vault_mismatch')) return 'pw_err_mismatch';
  if (hasErrorCode(e, 'decrypt_failed')) return 'pw_err_decrypt';
  if (hasErrorCode(e, 'recovery_invalid')) return 'lock_recovery_invalid';
  if (hasErrorCode(e, 'key_changed')) return 'pw_err_key_changed';
  if (hasErrorCode(e, 'secrets_unread')) return 'pw_err_secrets_unread';
  if (hasErrorCode(e, 'vault_unsupported')) return 'pw_err_vault_unsupported';
  if (hasErrorCode(e, 'recovery_unused')) return 'pw_err_recovery_unused';
  if (hasErrorCode(e, 'vault_opened')) return 'pw_err_vault_opened';
  if (hasErrorCode(e, 'recovery_held')) return 'lock_err_recovery_held';
  if (hasErrorCode(e, 'other') && (e as AppError).message === ERR_NOT_MISMATCH) return 'pw_err_not_mismatch';
  if (hasErrorCode(e, 'other') && (e as AppError).message === ERR_NO_VAULT) return 'pw_err_no_vault';
  if (hasErrorCode(e, 'other') && (e as AppError).message === ERR_KEYS_CHANGED) return 'pw_err_keys_changed';
  return null;
}

/**
 * The seconds left of the wait after wrong secrets in a row, when `e` is
 * that refusal (`lock_wait`: its `message` is the number, not words), else
 * null. During the wait no secret is tried, the right one included: the
 * words are `lock_wait` with `{n}` (`formatError`), never «wrong».
 */
export function lockWaitSeconds(e: unknown): string | null {
  if (!hasErrorCode(e, 'lock_wait')) return null;
  const n = Number.parseInt(String((e as { message?: unknown }).message ?? ''), 10);
  return String(Number.isFinite(n) && n > 0 ? n : 1);
}
