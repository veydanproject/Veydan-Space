// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// F1 of the second QA of 2026-12-10: the app closed on the backup of a new account before «I have saved it», and the
// next start had a whole account, no wizard, and the screen of the protection calling the backup «Saved».

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { clearOwed, isOwed, markOwed, owedKey } from './backupOwed';

function memoryStorage() {
  const kept = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => kept.get(k) ?? null,
    setItem: (k: string, v: string) => void kept.set(k, v),
    removeItem: (k: string) => void kept.delete(k),
  });
  return kept;
}

const A = 'ab'.repeat(32);
const B = 'cd'.repeat(32);

describe('the copy of a new key owed', () => {
  beforeEach(() => {
    memoryStorage();
  });

  it('is marked per account, read back, and cleared', () => {
    expect(isOwed(A)).toBe(false);
    markOwed(A);
    expect(isOwed(A)).toBe(true);
    expect(isOwed(B)).toBe(false);
    expect(localStorage.getItem(owedKey(A))).toBe('1');
    clearOwed(A);
    expect(isOwed(A)).toBe(false);
    // No account, nothing owed and nothing written.
    markOwed('');
    expect(isOwed('')).toBe(false);
    expect(isOwed(null)).toBe(false);
    clearOwed(undefined);
  });

  it('is nothing where the storage fails', () => {
    vi.stubGlobal('localStorage', {
      getItem: () => { throw new Error('denied'); },
      setItem: () => { throw new Error('denied'); },
      removeItem: () => { throw new Error('denied'); },
    });
    expect(() => markOwed(A)).not.toThrow();
    expect(isOwed(A)).toBe(false);
    expect(() => clearOwed(A)).not.toThrow();
  });

  it('keeps the first start open at the account across a restart, until a new copy is said to be kept', async () => {
    const { messengerStore: store } = await import('../store.svelte');
    await store.createIdentity('a long password');
    const pubkey = store.identity?.pubkey ?? '';
    // Read through a function: the type of a field set to null would stay null for the checker.
    const shown = () => store.pendingBackup;
    // On the screen: the backup is shown, the copy owed is the one shown.
    expect(store.pendingBackup).not.toBeNull();
    expect(isOwed(pubkey)).toBe(true);
    expect(store.backupOwed).toBe(false);
    // The app closes before «I have saved it»: the backup was in memory alone. The next start reads the account.
    store.pendingBackup = null;
    await store.refresh();
    expect(store.identity?.pubkey).toBe(pubkey);
    expect(store.backupOwed).toBe(true);
    expect(store.needsOnboarding).toBe(true);
    // A new copy with a new password, shown as at the first start, and kept by the same tick.
    await store.remakeBackup('another long password');
    expect(shown()?.pubkey).toBe(pubkey);
    expect(shown()?.ncryptsec).toBeTruthy();
    // The demo account holds the protection key: the new copy carries it and names it as the making named it
    // (№1 of the review of 2026-12-12: made is not kept, the tick below is what counts it).
    expect(shown()?.pqGeneration).toBe(1);
    expect(shown()?.pqMark).toBeTruthy();
    const shownMark = shown()?.pqMark;
    expect(store.backupOwed).toBe(false);
    const { messengerApi } = await import('../api');
    const kept = vi.spyOn(messengerApi.pq, 'backupKept');
    await store.ackBackup();
    expect(kept).toHaveBeenCalledWith(1, shownMark);
    expect((await messengerApi.pq.status()).backup_generation).toBe(1);
    kept.mockRestore();
    expect(isOwed(pubkey)).toBe(false);
    expect(store.backupOwed).toBe(false);
    await store.refresh();
    expect(store.backupOwed).toBe(false);
    // An account removed takes its mark along.
    markOwed(pubkey);
    await store.refresh();
    expect(store.backupOwed).toBe(true);
    await store.deleteIdentity();
    expect(isOwed(pubkey)).toBe(false);
    expect(store.backupOwed).toBe(false);
    // The first import of the whole messenger store and two keys sealed under a password: past the 5 s default on a
    // loaded runner (PR Gate of #164).
  }, 30_000);
});
