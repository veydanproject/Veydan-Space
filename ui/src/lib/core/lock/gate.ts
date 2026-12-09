// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/**
 * What the lock gate shows. A recovery unlocks the app before its last step:
 * `appLock.recover()` returns the new status (unlocked) and the new recovery
 * key together, and the key is shown once, on step 3. The gate stays up while
 * the recovery flow is open or its key is not confirmed (`appLock.gated`), so
 * that step is seen; the flow's Done opens the app. A lock before Done shows
 * the PIN screen: the key is not shown on a locked screen.
 */
export function gateScreen(s: {
  ready: boolean;
  /** The first read of the lock status failed: nothing is known, so nothing opens. */
  failed?: boolean;
  locked: boolean;
  recovering: boolean;
  /** A recovery issued a key that step 3 has not had confirmed yet. */
  keyPending: boolean;
}): 'blank' | 'error' | 'lock' | 'recover' | 'app' {
  if (s.failed) return 'error';
  if (!s.ready) return 'blank';
  if (s.locked) return s.recovering ? 'recover' : 'lock';
  if (s.recovering || s.keyPending) return 'recover';
  return 'app';
}

/**
 * The step the recovery flow opens on: the new key's (3) when a recovery
 * issued one and the app is unlocked — after a lock that came before Done —,
 * otherwise the first.
 */
export function recoveryStep(s: { locked: boolean; newKey: string | null }): 1 | 3 {
  return s.newKey !== null && !s.locked ? 3 : 1;
}

/**
 * What a read of the lock status leaves: the app is ready only when the read
 * answered. An unanswered read is not "unlocked" — the gate fails closed and
 * offers to read again; a read after the first one that fails keeps the
 * status already known.
 */
export function afterStatusRead(ok: boolean, wasReady: boolean): { ready: boolean; failed: boolean } {
  if (ok) return { ready: true, failed: false };
  return { ready: wasReady, failed: !wasReady };
}

/**
 * Whether the lock form offers the reset of the vault under the notice of a
 * mismatch: only where a module gives one, the lock does not open the key
 * of the vault, and the reset would delete nothing unread. While the secret
 * boxes hold values nothing reads now (`secrets_unread`: the key of the
 * messenger, the post-quantum secret of the account), the reset would be
 * their end, the backend refuses it, and the form shows the notice alone.
 */
export function offersVaultReset(s: {
  hasReset: boolean;
  vault: string;
  secretsUnread: boolean;
  /** `LockStatus.reset_carries`: the reset would carry what this session reads to the new key, so it loses nothing unread. */
  resetCarries?: boolean;
  /** `LockStatus.unsupported`: a newer app wrote the vault, the reset is refused whatever else is true. */
  unsupported?: boolean;
}): boolean {
  if (!s.hasReset || s.vault !== 'mismatch' || s.unsupported) return false;
  return !s.secretsUnread || s.resetCarries === true;
}

/**
 * Whether the settings of the lock offer a new recovery key of the lock's own: not while the 12 words of
 * Veydan Cloud hold the recovery (`recovery_held`, one set of words per account) — the command would be
 * refused with `recovery_held` — and not on a lock whose key already is those words (the Cloud reissues them).
 */
export function offersOwnRecoveryKey(s: { recoveryHeld: boolean; version: number | null }): boolean {
  return !s.recoveryHeld && s.version !== 2;
}

/**
 * Whether the key card is the one of words held by the Cloud: the lock was set or recovered and made no key
 * (`recovery_key: null`) because the recovery is held. A change of the secret of a lock that has its key made
 * none either, and shows no card.
 */
export function showsHeldCard(s: { recoveryHeld: boolean; madeKey: string | null; wasEnabled: boolean }): boolean {
  return s.recoveryHeld && s.madeKey === null && !s.wasEnabled;
}

/**
 * Whether «Забыл пароль» offers the way of another module beside the 12
 * words (the trusted people of the cloud): only where a module gives one
 * and the lock's second wrap is the 12 words — the trusted people hold
 * shares of that key, and an older code of 24 characters is not one.
 */
export function offersOtherWay(s: { hasWay: boolean; hasRecovery: boolean; version: number | null }): boolean {
  return s.hasWay && s.hasRecovery && s.version === 2;
}

/**
 * Whether the locked screen opens the way of another module again: a
 * request of it runs on this device (the person went to phone the trusted
 * people and came back, or the lock engaged while they waited), the lock
 * is closed and nothing else of the recovery is on the screen.
 */
export function reopensOtherWay(s: { locked: boolean; recovering: boolean; offered: boolean; running: boolean }): boolean {
  return s.locked && !s.recovering && s.offered && s.running;
}

/**
 * Where the arrow of the header goes inside the way of another module: back
 * to the 12 words while no request of it runs (its first form, a request
 * that expired), to the locked screen while one runs — the request lives on,
 * and «Забыл пароль» opens it again (`reopensOtherWay`).
 */
export function backOfOtherWay(running: boolean): 'words' | 'lock' {
  return running ? 'lock' : 'words';
}
