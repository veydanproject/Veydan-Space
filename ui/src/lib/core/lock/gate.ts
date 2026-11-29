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
