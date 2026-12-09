// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { afterStatusRead, backOfOtherWay, gateScreen, offersOtherWay, offersVaultReset, recoveryStep, reopensOtherWay } from './gate';

const unlocked = { enabled: true, locked: false, timeout_min: 5, vault: 'none', kind: 'pin', hint: null, has_recovery: true };
const lockCalls = vi.hoisted(() => ({
  recover: vi.fn(),
  status: vi.fn(),
  lock: vi.fn(),
}));
vi.mock('$lib/core/api', () => ({ api: { lock: lockCalls } }));

const { appLock } = await import('./store.svelte');

describe('the reset of the vault in the lock form', () => {
  it('is offered for a mismatched vault whose boxes hold nothing unread', () => {
    expect(offersVaultReset({ hasReset: true, vault: 'mismatch', secretsUnread: false })).toBe(true);
  });

  it('is not offered while it would delete secrets nothing reads now', () => {
    // The key of the messenger under the key the lock does not open: its only copy.
    expect(offersVaultReset({ hasReset: true, vault: 'mismatch', secretsUnread: true })).toBe(false);
  });

  it('is not offered without a mismatch or without a module that resets', () => {
    expect(offersVaultReset({ hasReset: true, vault: 'ok', secretsUnread: false })).toBe(false);
    expect(offersVaultReset({ hasReset: false, vault: 'mismatch', secretsUnread: false })).toBe(false);
  });
});

describe('the lock gate', () => {
  it('keeps the recovery flow up after the recovery unlocked the app', () => {
    // Step 3 (the new recovery key) comes after `recover()` reported "unlocked".
    expect(gateScreen({ ready: true, locked: false, recovering: true, keyPending: true })).toBe('recover');
    // The flow is closed but its key was not confirmed: still the flow.
    expect(gateScreen({ ready: true, locked: false, recovering: false, keyPending: true })).toBe('recover');
  });

  it('shows the app once the flow is done, and the lock screen while locked', () => {
    expect(gateScreen({ ready: true, locked: false, recovering: false, keyPending: false })).toBe('app');
    expect(gateScreen({ ready: true, locked: true, recovering: false, keyPending: false })).toBe('lock');
    expect(gateScreen({ ready: true, locked: true, recovering: true, keyPending: false })).toBe('recover');
    expect(gateScreen({ ready: false, locked: false, recovering: false, keyPending: false })).toBe('blank');
  });

  it('never shows a pending key on a locked screen', () => {
    expect(gateScreen({ ready: true, locked: true, recovering: false, keyPending: true })).toBe('lock');
    expect(recoveryStep({ locked: true, newKey: 'KEY' })).toBe(1);
    expect(recoveryStep({ locked: false, newKey: 'KEY' })).toBe(3);
    expect(recoveryStep({ locked: false, newKey: null })).toBe(1);
  });
});

describe('the recovery in the lock store', () => {
  beforeEach(() => {
    appLock.finishRecovery();
    appLock.status = { ...unlocked, locked: true } as typeof appLock.status;
  });

  it('keeps the app gated from the recovery until step 3 is confirmed', async () => {
    lockCalls.recover.mockResolvedValueOnce({ ...unlocked, recovery_key: 'AAAA-BBBB' });
    appLock.recovering = true;
    expect(appLock.gated).toBe(true);
    await appLock.recover('OLD', { password: '1234', kind: 'pin', hint: null });
    // The backend says unlocked; the shells still show nothing of the app.
    expect(appLock.locked).toBe(false);
    expect(appLock.gated).toBe(true);
    expect(appLock.newRecoveryKey).toBe('AAAA-BBBB');
    appLock.finishRecovery();
    expect(appLock.gated).toBe(false);
    expect(appLock.newRecoveryKey).toBeNull();
  });

  it('keeps the new key through a lock before Done', async () => {
    lockCalls.recover.mockResolvedValueOnce({ ...unlocked, recovery_key: 'CCCC-DDDD' });
    lockCalls.lock.mockResolvedValueOnce({ ...unlocked, locked: true });
    appLock.recovering = true;
    await appLock.recover('OLD', { password: '1234', kind: 'pin', hint: null });
    await appLock.lock();
    // What AppLockGate does on a lock: the flow closes, the key stays.
    appLock.recovering = false;
    expect(gateScreen({ ready: true, locked: appLock.locked, recovering: appLock.recovering, keyPending: appLock.newRecoveryKey !== null })).toBe('lock');
    appLock.status = { ...unlocked } as typeof appLock.status;
    expect(gateScreen({ ready: true, locked: appLock.locked, recovering: appLock.recovering, keyPending: appLock.newRecoveryKey !== null })).toBe('recover');
    expect(recoveryStep({ locked: appLock.locked, newKey: appLock.newRecoveryKey })).toBe(3);
    expect(appLock.newRecoveryKey).toBe('CCCC-DDDD');
  });
});

describe('the way of another module (the trusted people)', () => {
  it('is offered only with a module that gives it and a lock of the 12 words', () => {
    expect(offersOtherWay({ hasWay: true, hasRecovery: true, version: 2 })).toBe(true);
    // Notes or Pass alone: no module gives one.
    expect(offersOtherWay({ hasWay: false, hasRecovery: true, version: 2 })).toBe(false);
    // An older lock with a code of 24 characters: the trusted people hold no share of it.
    expect(offersOtherWay({ hasWay: true, hasRecovery: true, version: 1 })).toBe(false);
    expect(offersOtherWay({ hasWay: true, hasRecovery: false, version: null })).toBe(false);
  });

  it('opens again on the locked screen while its request runs', () => {
    const at = { locked: true, recovering: false, offered: true, running: true };
    expect(reopensOtherWay(at)).toBe(true);
    expect(reopensOtherWay({ ...at, running: false })).toBe(false);
    // The flow is on the screen already, or the app is open: nothing to reopen.
    expect(reopensOtherWay({ ...at, recovering: true })).toBe(false);
    expect(reopensOtherWay({ ...at, locked: false })).toBe(false);
    expect(reopensOtherWay({ ...at, offered: false })).toBe(false);
  });

  it('shows the words it put together once, through a lock before Done', async () => {
    lockCalls.lock.mockResolvedValueOnce({ ...unlocked, locked: true });
    lockCalls.status.mockResolvedValueOnce({ ...unlocked });
    appLock.finishRecovery();
    appLock.recovering = true;
    appLock.recoverOther = true;
    appLock.status = { ...unlocked, locked: true } as typeof appLock.status;
    await appLock.keepWords('a b c d e f g h i j k l', null);
    appLock.recoverOther = false;
    expect(appLock.keyKept).toBe(true);
    expect(appLock.gated).toBe(true);
    await appLock.lock();
    appLock.recovering = false;
    expect(gateScreen({ ready: true, locked: appLock.locked, recovering: appLock.recovering, keyPending: appLock.newRecoveryKey !== null })).toBe('lock');
    appLock.status = { ...unlocked } as typeof appLock.status;
    expect(recoveryStep({ locked: appLock.locked, newKey: appLock.newRecoveryKey })).toBe(3);
    appLock.finishRecovery();
    expect([appLock.newRecoveryKey, appLock.keyKept, appLock.recoverOther, appLock.gated]).toEqual([null, false, false, false]);
  });
});

describe('the lock opened by the other way, without the event of the backend', () => {
  it('shows the app after Done, and a read begun before cannot close it again', async () => {
    appLock.finishRecovery();
    appLock.status = { ...unlocked, locked: true } as typeof appLock.status;
    // A read begun while the lock was closed answers late, with the lock closed.
    let late: (v: unknown) => void = () => {};
    lockCalls.status.mockReturnValueOnce(new Promise((r) => (late = r)));
    const before = appLock.refresh();
    appLock.recovering = true;
    appLock.recoverOther = true;
    // The read of keepWords itself never answers: no event, no status.
    lockCalls.status.mockReturnValueOnce(new Promise(() => {}));
    void appLock.keepWords('a b c d e f g h i j k l', null);
    appLock.recoverOther = false;
    late({ ...unlocked, locked: true });
    await before;
    expect(appLock.locked).toBe(false);
    expect(recoveryStep({ locked: appLock.locked, newKey: appLock.newRecoveryKey })).toBe(3);
    // «Готово» of step 3.
    appLock.finishRecovery();
    expect(gateScreen({ ready: true, locked: appLock.locked, recovering: appLock.recovering, keyPending: appLock.newRecoveryKey !== null })).toBe('app');
    lockCalls.status.mockReset();
  });

  it('goes back to the words from its form, and to the locked screen while a request runs', () => {
    expect(backOfOtherWay(false)).toBe('words');
    expect(backOfOtherWay(true)).toBe('lock');
  });
});

describe('a lock status that does not answer', () => {
  it('fails closed: an error screen, never the app', () => {
    expect(gateScreen({ ready: false, failed: true, locked: false, recovering: false, keyPending: false })).toBe('error');
    expect(afterStatusRead(false, false)).toEqual({ ready: false, failed: true });
    expect(afterStatusRead(true, false)).toEqual({ ready: true, failed: false });
    // A later read that fails keeps the status already known.
    expect(afterStatusRead(false, true)).toEqual({ ready: true, failed: false });
  });

  it('is ready only after a read answered, and a retry can recover', async () => {
    const fresh = new (appLock.constructor as new () => typeof appLock)();
    lockCalls.status.mockRejectedValueOnce(new Error('denied'));
    await fresh.refresh();
    expect(fresh.ready).toBe(false);
    expect(fresh.failed).toBe(true);
    lockCalls.status.mockResolvedValueOnce({ ...unlocked, locked: true });
    await fresh.refresh();
    expect(fresh.ready).toBe(true);
    expect(fresh.failed).toBe(false);
    expect(fresh.locked).toBe(true);
  });

  it('shows the lock at once on the locked event', () => {
    lockCalls.status.mockReturnValue(new Promise(() => {}));
    appLock.status = { ...unlocked } as typeof appLock.status;
    appLock.markLocked();
    expect(appLock.locked).toBe(true);
    lockCalls.status.mockReset();
  });
});
