// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The reset of the vault in the lock form (platform-spec 8, «Сброс»): what its confirmation says, and the
// check made once the person has said yes.

import type { LockStatus } from '$lib/core/types';
import type { TranslationKey } from '$lib/core/i18n';
import type { ModuleDef } from '$lib/core/module';
import { offersVaultReset } from './gate';

/**
 * The paragraphs of the confirmation of the reset. The reset goes only where the lock does not open the vault
 * (`ERR_NOT_MISMATCH`), deletes the saved passwords no key at hand reads — on every device of the person: the
 * passwords sync their deletes, and the new key row syncs — and carries to the new key what a key at hand
 * reads, every value the other modules keep under the lock among it, or the backend refuses the whole
 * (`secrets_unread`). So it says the passwords go everywhere and what to try first (the PIN set on the other
 * device, the recovery key), and names no module's loss: `ModuleDef.vaultResetNote` is for the give-up and the
 * demo data, where those values do go. Where a module of the product keeps keys under the lock (`keepsKeys`),
 * the confirmation says they stay — true of every reset that goes.
 */
export function resetConfirmKeys(keepsKeys: boolean): TranslationKey[] {
  return keepsKeys ? ['pw_reset_confirm', 'pw_reset_keeps_keys'] : ['pw_reset_confirm'];
}

/** Whether a module of the product, switched on or off, keeps values in the boxes of the lock (`vaultBoxes`). */
export function keepsKeys(registry: { readonly modules: readonly Pick<ModuleDef, 'vaultBoxes'>[] }): boolean {
  return registry.modules.some((m) => (m.vaultBoxes?.length ?? 0) > 0);
}

/**
 * Whether the reset may be asked for: the current secret is given, and where the vault has a recovery key
 * (`asksRecovery`: `asksRecoveryFirst`) the person said it is not to be had — the backend refuses the reset
 * without that word (`recovery_unused`), as it refuses the give-up.
 */
export function resetReady(s: { current: string; asksRecovery: boolean; saidNoRecovery: boolean }): boolean {
  return s.current.length > 0 && (!s.asksRecovery || s.saidNoRecovery);
}

/** What of the status decides whether the reset is still offered (`offersVaultReset`). */
export type ResetStatus = Pick<LockStatus, 'vault' | 'secrets_unread' | 'reset_carries' | 'unsupported'>;

/**
 * The reset behind its confirmation. The dialog takes its time, and the vault may open meanwhile (a synced
 * row, an unlock elsewhere): the status is read again once the person said yes, and the reset goes only while
 * the form would still offer it — a mismatch, nothing unread it would lose. Otherwise nothing happens and
 * nothing is said: the notice of the mismatch goes with the status. The backend asks the same in the
 * judgement the reset stands on (`ERR_NOT_MISMATCH`), so a vault that opens after this read is not emptied
 * either.
 */
export async function resetIfStillMismatched(d: {
  /** The confirmation: true when the person said yes. */
  confirm: () => Promise<boolean>;
  /** The status of the lock, read anew. */
  status: () => Promise<ResetStatus>;
  hasReset: boolean;
  reset: () => Promise<void>;
}): Promise<'cancelled' | 'not_offered' | 'reset'> {
  if (!(await d.confirm())) return 'cancelled';
  const s = await d.status();
  const offered = offersVaultReset({
    hasReset: d.hasReset,
    vault: s.vault,
    secretsUnread: s.secrets_unread,
    resetCarries: s.reset_carries,
    unsupported: s.unsupported,
  });
  if (!offered) return 'not_offered';
  await d.reset();
  return 'reset';
}
