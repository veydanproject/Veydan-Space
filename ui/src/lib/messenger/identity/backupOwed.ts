// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The copy of a new key that the person has not said is kept (F1 of the second QA of 2026-12-10). The key backup made
// with a new account is shown once and never stored by the UI (`MessengerCreatedIdentity`); an app that closes before
// «I have saved it» loses it, and the account looked whole at the next start: the first start did not come back to it,
// and the screen of the protection called a copy nobody confirmed «Saved». The account is marked here when it is made
// and the mark goes with «I have saved it»: while it stands, the first start opens again at the account, where a new
// copy is made and shown, and the screen of the protection waits. One mark per account, on this device.

/** Where the mark of `pubkey` (64 hex) is kept. */
export const owedKey = (pubkey: string) => `veydan.msg.backup_owed.${pubkey}`;

/** The copy of the new key of `pubkey` is shown and not yet said to be kept. */
export function markOwed(pubkey: string): void {
  try {
    if (pubkey) localStorage.setItem(owedKey(pubkey), '1');
  } catch {
    /* No storage: the copy is owed for this run only, as `pendingBackup` says. */
  }
}

/** The person said the copy is kept, or the account left this device. */
export function clearOwed(pubkey: string | null | undefined): void {
  try {
    if (pubkey) localStorage.removeItem(owedKey(pubkey));
  } catch {
    /* No storage: nothing was kept. */
  }
}

/** Whether the copy of the key of `pubkey` is owed: made at its first start and never said to be kept. */
export function isOwed(pubkey: string | null | undefined): boolean {
  try {
    return !!pubkey && localStorage.getItem(owedKey(pubkey)) === '1';
  } catch {
    return false;
  }
}
