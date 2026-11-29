// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import type { LockKind } from '$lib/core/types';

export const LOCK_MIN_LEN = 4;

export type LockSecretIssue = 'short' | 'digits' | 'mismatch';

/** Mirrors the backend rules: min length, digits-only PIN, matching confirmation. */
export function lockSecretIssue(kind: LockKind, password: string, confirm: string): LockSecretIssue | null {
  const value = password.trim();
  if (value.length < LOCK_MIN_LEN) return 'short';
  if (kind === 'pin' && !/^\d+$/.test(value)) return 'digits';
  if (value !== confirm.trim()) return 'mismatch';
  return null;
}

export interface LockInputAttrs {
  inputmode: 'numeric' | 'text';
  pattern: string | undefined;
}

/** Input attributes that open the right keyboard for the secret kind. */
export function lockInputAttrs(kind: LockKind): LockInputAttrs {
  return kind === 'pin'
    ? { inputmode: 'numeric', pattern: '[0-9]*' }
    : { inputmode: 'text', pattern: undefined };
}

/** The text of `veydan_lock::ERR_WRONG`: the secret of a dangerous action is not the lock's. */
const ERR_WRONG = 'Wrong password';

/** The confirmation of a dangerous action got a secret that is not the lock's. */
export function isWrongSecret(e: unknown): boolean {
  return e != null && typeof e === 'object' && (e as { message?: unknown }).message === ERR_WRONG;
}
