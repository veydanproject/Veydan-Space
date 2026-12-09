// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The way out when the PIN does not open a key the vault replaced (platform-spec 8.1, pq-plan §11 row 108):
// the earlier PIN or the recovery key (`vault_replaced_keys_open`), or the word DELETE that gives up
// what only those keys read (`vault_replaced_keys_give_up`).

import type { LockStatus } from '$lib/core/types';
import type { TranslationKey } from '$lib/core/i18n';
import { vaultResetNotes, type Key, type ModuleDef } from '$lib/core/module';
import { ERR_KEYS_CHANGED } from '$lib/core/password-error';

/** Mirrors `GIVE_UP_WORD` of crates/lock/src/vault.rs: the word the person types, exactly. */
export const GIVE_UP_WORD = 'DELETE';
/** Mirrors `ERR_WRONG` of crates/lock/src/lib.rs: a secret that opens nothing arrives as `other` with this text. */
export const ERR_WRONG = 'Wrong password';
/** Mirrors `ERR_NOTHING_WAITS` of crates/lock/src/vault.rs: nothing is left to give up. */
export const ERR_NOTHING_WAITS = 'Nothing on this device waits for an earlier key';

/**
 * Whether the card of the rescue is shown: a replaced key waits for its secret (`closed` of
 * `vault_replaced_keys`), the lock does not open the key of the vault, or the boxes hold what nothing reads.
 */
export function rescueShown(s: { closed: number; status: Pick<LockStatus, 'vault' | 'secrets_unread' | 'unsupported'> }): boolean {
  return s.closed > 0 || s.status.vault === 'mismatch' || s.status.secrets_unread || s.status.unsupported;
}

/**
 * The state of the card: `update` — a newer app wrote the vault, nothing is offered but the update;
 * `closed` — a key waits for its secret; `done` — nothing waits and nothing is unread.
 */
export function rescueState(s: { closed: number; status: Pick<LockStatus, 'vault' | 'secrets_unread' | 'unsupported'> }): 'update' | 'closed' | 'done' {
  if (s.status.unsupported) return 'update';
  return s.closed > 0 || s.status.vault === 'mismatch' || s.status.secrets_unread ? 'closed' : 'done';
}

/**
 * Whether giving up, or the reset, asks for the recovery key first: the lock does not open the key of the vault,
 * the vault has a recovery key, which may read what would go (the messenger's key among it), and this session
 * does not hold the key of the vault — `asks_recovery` of the status, told by the rule the backend asks it by.
 * The person says they have none (`recoveryUnused: true`) or opens with it. Where the session holds that key
 * nothing under it goes, and the person is not asked to tick a box that is not true.
 */
export function asksRecoveryFirst(s: Pick<LockStatus, 'asks_recovery'>): boolean {
  return s.asks_recovery;
}

/**
 * What the give-up says goes, module by module: the notes of every module of the product (`modules` of the
 * registry, switched on or off: Chat switched off keeps its box, and Communities and Cloud go off with it) whose
 * boxes of the lock would lose values (`boxes`: `LockStatus.give_up_boxes`). A module whose boxes lose nothing
 * says nothing: in an open vault what its key reads stays.
 */
export function giveUpNotes(registry: { readonly modules: readonly Pick<ModuleDef, 'vaultResetNote' | 'vaultBoxes'>[] }, boxes: readonly string[]): Key[] {
  return registry.modules.flatMap((m) => vaultResetNotes(m, boxes));
}

/** Whether the word typed is the one that gives up, and the secret of the lock is given where there is a lock. */
export function giveUpReady(s: { typed: string; lockOn: boolean; secret: string; saidNoRecovery: boolean; asksRecovery: boolean }): boolean {
  if (s.typed.trim() !== GIVE_UP_WORD) return false;
  if (s.lockOn && !s.secret) return false;
  return !s.asksRecovery || s.saidNoRecovery;
}

/** What a refusal of the two commands comes to on the card. */
export type RescueRefusal = {
  /** The words, unless it is the wait (`wait`: the seconds, filled by `formatError`). */
  key: TranslationKey | null;
  /** `recovery`: the card offers the recovery key first; `refresh`: the status is read again; `stay`: nothing changes. */
  then: 'recovery' | 'refresh' | 'stay';
};

/** The refusal `e` of `vault_replaced_keys_open` or `vault_replaced_keys_give_up`, in words. */
export function rescueRefusal(e: unknown): RescueRefusal {
  const code = e != null && typeof e === 'object' ? (e as { code?: unknown }).code : undefined;
  const message = e != null && typeof e === 'object' ? (e as { message?: unknown }).message : undefined;
  switch (code) {
    case 'recovery_unused':
      return { key: 'lock_rescue_err_recovery', then: 'recovery' };
    case 'vault_opened':
      return { key: 'lock_rescue_err_opened', then: 'refresh' };
    case 'vault_unsupported':
      return { key: 'pw_err_vault_unsupported', then: 'refresh' };
    case 'secrets_unread':
      return { key: 'pw_err_secrets_unread', then: 'refresh' };
    case 'vault_locked':
      return { key: 'pw_err_locked', then: 'stay' };
    case 'lock_wait':
      return { key: null, then: 'stay' };
    case 'other':
      if (message === ERR_WRONG) return { key: 'lock_rescue_err_wrong', then: 'stay' };
      if (message === ERR_NOTHING_WAITS) return { key: 'lock_rescue_err_nothing', then: 'refresh' };
      // The row came by sync between the judgement and the write: read it again, the card follows.
      if (message === ERR_KEYS_CHANGED) return { key: 'pw_err_keys_changed', then: 'refresh' };
      return { key: null, then: 'stay' };
    default:
      return { key: null, then: 'stay' };
  }
}
