// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { mockCommand } from '$lib/core/api';
import { joinErrorKey } from '$lib/core/join-error';
import { vaultResetNotes } from '$lib/core/module';
import { acceptableManifest, vaultWord } from '$lib/core/sync/cloud';
import { translations } from '../i18n';
import { common } from './common';

describe('what giving up what is closed says the Cloud loses', () => {
  it('names the 12 words kept here and the shares of others, the two boxes of the lock the module keeps', () => {
    expect(vaultResetNotes(common)).toEqual(['cloud_vault_gone_words', 'cloud_vault_gone_shares']);
    // The boxes the notes speak of are those the Rust side keeps them in.
    const escrow = readFileSync(new URL('../../../../../crates/cloud/src/escrow.rs', import.meta.url), 'utf8');
    const trustee = readFileSync(new URL('../../../../../crates/cloud/src/trustee.rs', import.meta.url), 'utf8');
    expect(escrow).toContain('pub const BOX: &str = "cloud";');
    expect(escrow).toContain('pub const KEY_RK: &str = "recovery.rk";');
    expect(trustee).toContain('pub const BOX_SHARES: &str = "recovery_shares";');
  });

  it('names only what goes: the words with the box `cloud`, the shares with `recovery_shares`', () => {
    expect(vaultResetNotes(common, ['cloud'])).toEqual(['cloud_vault_gone_words']);
    expect(vaultResetNotes(common, ['recovery_shares'])).toEqual(['cloud_vault_gone_shares']);
    expect(vaultResetNotes(common, ['messenger', 'communities'])).toEqual([]);
    expect(common.vaultBoxes).toEqual(['cloud', 'recovery_shares']);
  });

  it('asks for no sign-in: the account comes back with the key of the messenger', () => {
    for (const key of ['cloud_vault_gone_words', 'cloud_vault_gone_shares'] as const) {
      expect(translations.en[key]).not.toMatch(/sign in/i);
      expect(translations.ru[key]).not.toMatch(/войдите|вход/i);
    }
  });
});

describe('the card «Write down 12 words» of the first steps', () => {
  // F2 of the QA of 2026-12-10: a device the account was brought to by a link asked for words the account had.
  it('is done when the words are issued here or another device of the account says it wrote them', async () => {
    const item = common.setup?.find((s) => s.id === 'recovery-words');
    const base = { issued: false, generation: 0, escrow_written_at: null, lock_recovery_version: null, lock_words: 'no_lock' };
    mockCommand('cloud_recovery_status', { ...base });
    expect(await item?.done()).toBe(false);
    mockCommand('cloud_recovery_status', { ...base, words_elsewhere: true });
    expect(await item?.done()).toBe(true);
    mockCommand('cloud_recovery_status', { ...base, issued: true, generation: 1 });
    expect(await item?.done()).toBe(true);
  });
});

describe('the 12 words on the mandatory screen of the protection', () => {
  it('are given to the messenger through its seam while the module runs, and taken back when it stops', async () => {
    const { recoveryWords } = await import('$lib/messenger/seams/words.svelte');
    const { default: PqWords } = await import('$lib/cloud/PqWords.svelte');
    expect(recoveryWords.component).toBeNull();
    await common.start?.();
    expect(recoveryWords.component).toBe(PqWords);
    // Started twice (the switch of the messenger), given once: one stop takes them back.
    await common.start?.();
    common.stop?.();
    expect(recoveryWords.component).toBeNull();
  });
});

describe('a refusal of the vault met by the core (the first start, the sync settings)', () => {
  const downgraded = { code: 'other', message: 'vault_downgraded: the account has a post-quantum secret and the vault in the storage opens without it: join it only if it is yours' };
  const manifest = 'cd'.repeat(32);
  const refused = { storage: 'cloud', vault: 'v1', opens: false, why_not: 'downgraded', refused_manifest: manifest };

  it('is said in the sentence of the module, never the code', () => {
    expect(vaultWord(downgraded)).toEqual({ code: 'vault_downgraded', key: 'cloud_w_vault_downgraded' });
    expect(joinErrorKey(downgraded)).toBe('cloud_w_vault_downgraded');
    expect(vaultWord({ code: 'other', message: 'wrong passphrase' })).toBeNull();
  });

  it('offers the word on the manifest of the status of the vault, not one worked out by the screen', async () => {
    mockCommand('cloud_vault_status', refused);
    expect(await acceptableManifest(downgraded)).toBe(manifest);
    mockCommand('cloud_vault_status', { ...refused, why_not: 'needs_confirm' });
    expect(await acceptableManifest(downgraded)).toBeNull();
    mockCommand('cloud_vault_status', { ...refused, refused_manifest: null });
    expect(await acceptableManifest(downgraded)).toBeNull();
  });
});
