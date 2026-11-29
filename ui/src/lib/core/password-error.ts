// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { hasErrorCode } from '$lib/core/utils';
import type { TranslationKey } from '$lib/core/i18n';

/** User-facing text for a password-vault error, or null when it is not one. */
export function passwordErrorKey(e: unknown): TranslationKey | null {
  if (hasErrorCode(e, 'vault_locked')) return 'pw_err_locked';
  if (hasErrorCode(e, 'vault_mismatch')) return 'pw_err_mismatch';
  if (hasErrorCode(e, 'decrypt_failed')) return 'pw_err_decrypt';
  if (hasErrorCode(e, 'recovery_invalid')) return 'lock_recovery_invalid';
  return null;
}
