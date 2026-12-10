// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The restore by the 12 words outside its screen (QA 2026-12-10, F13): the gate of the lock takes the screen away in
// the middle of a restore of an account with a lock, and the screen that comes back goes on where it was.

import { describe, expect, it } from 'vitest';
import { mockCommand } from '$lib/core/api';
import type { CloudRestored } from '$lib/cloud/api';
import { WordsRestore } from '$lib/cloud/restoreFlow.svelte';
import restoreSource from '$lib/cloud/RestoreAccount.svelte?raw';
import trustedSource from '$lib/cloud/RecoverTrusted.svelte?raw';
import linkSource from '$lib/cloud/LinkNewDevice.svelte?raw';

const WORDS = 'abandon ability able about above absent absorb abstract absurd abuse access accident';
const restored: CloudRestored = { npub: '3f'.repeat(32), lock: 'opened', vault_joined: true, k: 0, n: 0, generation: 0, escrow_refreshed: null };

function refuse(code: string) {
  return () => {
    throw { code, message: code, request_id: null };
  };
}

describe('the restore by the 12 words (QA 2026-12-10)', () => {
  it('keeps what was typed and where it is while the gate of the lock has the screen, and ends at its done screen (F13)', async () => {
    mockCommand('cloud_restore_peek', { lock: true });
    const flow = new WordsRestore();
    flow.words = WORDS;
    await flow.next();
    expect(flow.needsSecret).toBe(true);

    // Offline on the first try: the same words and secret go again, and the storage is not said to be gone (F5).
    flow.secret = { ...flow.secret, mode: 'old', old: '4821' };
    mockCommand('cloud_restore_with_words', refuse('transport'));
    await flow.next();
    expect(flow.refusal?.code).toBe('transport');
    expect(flow.vaultAway).toBe(false);
    expect(flow.restoredHere).toBe(false);

    // The gate of the lock takes the screen away: everything waits for it.
    flow.left(true);
    expect(flow.words).toBe(WORDS);
    expect(flow.needsSecret).toBe(true);
    expect(flow.secret.old).toBe('4821');

    mockCommand('cloud_restore_with_words', restored);
    await flow.next();
    expect(flow.restored).toEqual(restored);
    expect(flow.refusal).toBeNull();
    // The account brought its lock, the gate took the screen again: the done screen is what comes back, not «0 of 12».
    flow.left(true);
    expect(flow.restored).toEqual(restored);

    // Left by the person: the next restore starts anew.
    flow.left(false);
    expect(flow.restored).toBeNull();
    expect(flow.words).toBe('');
    expect(flow.needsSecret).toBe(false);
    // The device was still restored by the words in force in this run: the last step of the first start says so (N3).
    expect(flow.restoredHere).toBe(true);
  });

  it('offers the restore without the storage only for a storage out of reach', async () => {
    mockCommand('cloud_restore_peek', { lock: false });
    mockCommand('cloud_restore_with_words', refuse('vault_unreachable'));
    const flow = new WordsRestore();
    flow.words = WORDS;
    await flow.next();
    expect(flow.vaultAway).toBe(true);
    mockCommand('cloud_restore_with_words', refuse('no_host'));
    await flow.next();
    expect(flow.vaultAway).toBe(false);
    expect(flow.refusal?.code).toBe('no_host');
  });

  it('says the network gone while the lock is taken as Veydan Cloud not reached, keeps the secret typed, and the same try goes (N2)', async () => {
    let given: unknown = null;
    mockCommand('cloud_restore_peek', { lock: true });
    const flow = new WordsRestore();
    flow.words = WORDS;
    await flow.next();
    flow.secret = { ...flow.secret, mode: 'old', old: '4821' };
    // What the backend says now of a key row the network did not let come («Забираем замок из хранилища…»).
    mockCommand('cloud_restore_with_words', refuse('no_host'));
    await flow.next();
    expect(flow.refusal?.code).toBe('no_host');
    expect(flow.needsSecret).toBe(true);
    expect(flow.secret.old).toBe('4821');
    // Said as Veydan Cloud not reached, never as a storage that wants the PIN before.
    expect(restoreSource).toContain("if (OFFLINE_CODES.includes(e.code)) return tr('cloud_err_no_host');");

    mockCommand('cloud_restore_with_words', (args: unknown) => {
      given = args;
      return restored;
    });
    await flow.next();
    expect(flow.restored).toEqual(restored);
    expect(given).toMatchObject({ words: WORDS, password: '4821', old: true });
  });

  it('is the one restore of the run on its screen, given back after the gate (F13)', () => {
    expect(restoreSource).toContain('wordsRestore');
    expect(restoreSource).toMatch(/left\(appLock\.gated\)/);
  });

  it('never shows the raw text of a refusal (the addresses of the servers) after its words (F5)', () => {
    for (const source of [restoreSource, trustedSource, linkSource]) {
      expect(source).not.toMatch(/\.message\b/);
      expect(source).toContain('cloud_err_no_host');
    }
  });
});
