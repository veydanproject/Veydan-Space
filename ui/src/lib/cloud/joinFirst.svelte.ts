// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The step of the 12 words of the first start on a device that is not in the
// vault of its account while one is there (QA 2026-12-10, F9): a device
// signed in with its key alone. The copy for recovery carries the vault, so
// the device joins it first — the vault is there, nothing «will be turned
// on» — and «Show 12 words» comes only after the join. A join refused
// because the device is to be confirmed offers the confirmation, never the
// words it could not show.

import type { TranslationKey } from '$lib/core/i18n';
import { joinErrorKey } from '$lib/core/join-error';
import { cloudVaultExists, connectCloudVault } from '$lib/core/sync/cloud';
import { asCloudError } from '$lib/cloud/api';
import { recoveryRefusal } from '$lib/cloud/recoveryKey';
import { vaultWordOf } from '$lib/cloud/vaultWords';
import type { VaultState } from '$lib/cloud/vault';

/** The word of a join refused because this device holds no protection key of the account yet. */
export const NEEDS_CONFIRM = 'vault_needs_confirm';

/** A refused join in words, and whether the way on is the confirmation of this device. */
export function joinRefusal(e: unknown, tr: (key: TranslationKey) => string): { unconfirmed: boolean; text: string } {
  const key = joinErrorKey(e);
  return {
    unconfirmed: vaultWordOf(e) === NEEDS_CONFIRM,
    text: key ? tr(key) : recoveryRefusal(asCloudError(e), tr),
  };
}

export class JoinFirst {
  /** The vault of the account is there and this device is not in it: it joins first, the words come after. */
  needed = $state(false);
  busy = $state(false);
  /** The join was refused because this device is to be confirmed: the confirmation is offered in place of the words. */
  unconfirmed = $state(false);
  error = $state('');

  /** Whether the device joins first: bound to nothing, and the storage of Veydan Cloud holds a vault. */
  async look(vault: VaultState): Promise<void> {
    this.needed = vault === 'none' && (await cloudVaultExists());
  }

  /** The join: true once this device is in the vault of the account. */
  async join(plan: string | null, tr: (key: TranslationKey) => string): Promise<boolean> {
    if (this.busy) return false;
    this.busy = true;
    this.error = '';
    this.unconfirmed = false;
    try {
      await connectCloudVault(plan);
      this.needed = false;
      return true;
    } catch (e) {
      ({ unconfirmed: this.unconfirmed, text: this.error } = joinRefusal(e, tr));
      return false;
    } finally {
      this.busy = false;
    }
  }
}
