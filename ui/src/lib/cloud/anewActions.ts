// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The word of the person that deletes the old vault anyway (cloud-recovery.md 14.13, D36): sent with the
// reading the screen showed, and when the old vault changed meanwhile the status is read again and the
// screen asks again.

import { asCloudError, cloudApi, type CloudError, type CloudVaultStatus } from '$lib/cloud/api';
import { deleteOldView, isStale, type DeleteOldView } from '$lib/cloud/vaultWords';

/** What came of the word. */
export type DeleteOldResult =
  /** Deleted, or on its way: the status after it. */
  | { kind: 'done'; status: CloudVaultStatus }
  /** The old vault changed since the screen read it: the new status and the new list (null: nothing left to confirm). Nothing was deleted. */
  | { kind: 'stale'; status: CloudVaultStatus; view: DeleteOldView | null }
  /** Refused: the refusal; `gone` — there is nothing left to confirm (the status is read again by the caller). */
  | { kind: 'refused'; error: CloudError; gone: boolean };

/** Codes after which the word has nothing to act on. */
const NOTHING_TO_CONFIRM = new Set(['anew_delete_not_waiting', 'anew_none', 'anew_deleting']);

/** `cloud_vault_start_anew_delete_old` with `readAt` of the reading shown. */
export async function deleteOldAnyway(shown: DeleteOldView): Promise<DeleteOldResult> {
  try {
    return { kind: 'done', status: await cloudApi.vaultStartAnewDeleteOld(shown.readAt) };
  } catch (e) {
    const error = asCloudError(e);
    if (!isStale(error)) return { kind: 'refused', error, gone: NOTHING_TO_CONFIRM.has(error.code) };
    try {
      const status = await cloudApi.vaultStatus();
      return { kind: 'stale', status, view: deleteOldView(status) };
    } catch (e2) {
      return { kind: 'refused', error: asCloudError(e2), gone: false };
    }
  }
}
