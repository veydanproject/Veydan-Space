// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { asksRecoveryFirst, ERR_NOTHING_WAITS, ERR_WRONG, giveUpNotes, giveUpReady, GIVE_UP_WORD, rescueRefusal, rescueShown, rescueState } from './rescue';
import { ERR_KEYS_CHANGED } from '$lib/core/password-error';
import type { Key, ModuleDef } from '$lib/core/module';
import { offersOwnRecoveryKey, offersVaultReset, showsHeldCard } from './gate';

const ok = { vault: 'ok', secrets_unread: false, unsupported: false } as const;

describe('the words of the lock mirror the Rust ones', () => {
  it('are the texts of crates/lock', () => {
    const lib = readFileSync(new URL('../../../../../crates/lock/src/lib.rs', import.meta.url), 'utf8');
    const vault = readFileSync(new URL('../../../../../crates/lock/src/vault.rs', import.meta.url), 'utf8');
    expect(lib).toContain(`pub const ERR_WRONG: &str = "${ERR_WRONG}";`);
    expect(vault).toContain(`pub const ERR_NOTHING_WAITS: &str = "${ERR_NOTHING_WAITS}";`);
    expect(vault).toContain(`pub const GIVE_UP_WORD: &str = "${GIVE_UP_WORD}";`);
  });
});

describe('the card of the rescue', () => {
  it('shows when a key waits, the lock mismatches or something is unread', () => {
    expect(rescueShown({ closed: 0, status: ok })).toBe(false);
    expect(rescueShown({ closed: 2, status: ok })).toBe(true);
    expect(rescueShown({ closed: 0, status: { ...ok, vault: 'mismatch' } })).toBe(true);
    expect(rescueShown({ closed: 0, status: { ...ok, secrets_unread: true } })).toBe(true);
  });

  it('offers nothing but the update for a vault of a newer app', () => {
    expect(rescueState({ closed: 3, status: { ...ok, unsupported: true } })).toBe('update');
    expect(rescueState({ closed: 3, status: ok })).toBe('closed');
    expect(rescueState({ closed: 0, status: { ...ok, secrets_unread: true } })).toBe('closed');
    expect(rescueState({ closed: 0, status: { ...ok, vault: 'mismatch' } })).toBe('closed');
  });

  it('asks for the recovery key first where the backend asks it, by the flag of the status', () => {
    expect(asksRecoveryFirst({ asks_recovery: true })).toBe(true);
    // A mismatch of a vault with a recovery key whose key this session holds: nothing under it goes, nothing asked.
    const held = { vault: 'mismatch', has_recovery: true, asks_recovery: false } as const;
    expect(asksRecoveryFirst(held)).toBe(false);
    const lib = readFileSync(new URL('../../../../../crates/lock/src/lib.rs', import.meta.url), 'utf8');
    expect(lib).toContain('pub asks_recovery: bool,');
    expect(lib).toContain('asks_recovery: self.asks_recovery().await.unwrap_or(false),');
  });

  it('gives up only on the exact word, the secret of the lock and the word about the recovery key', () => {
    const base = { typed: 'DELETE', lockOn: false, secret: '', saidNoRecovery: false, asksRecovery: false };
    expect(giveUpReady(base)).toBe(true);
    expect(giveUpReady({ ...base, typed: 'delete' })).toBe(false);
    expect(giveUpReady({ ...base, typed: '' })).toBe(false);
    expect(giveUpReady({ ...base, lockOn: true })).toBe(false);
    expect(giveUpReady({ ...base, lockOn: true, secret: '4821' })).toBe(true);
    expect(giveUpReady({ ...base, asksRecovery: true })).toBe(false);
    expect(giveUpReady({ ...base, asksRecovery: true, saidNoRecovery: true })).toBe(true);
  });

  it('gives each refusal its own words', () => {
    expect(rescueRefusal({ code: 'recovery_unused' })).toEqual({ key: 'lock_rescue_err_recovery', then: 'recovery' });
    expect(rescueRefusal({ code: 'vault_opened' }).then).toBe('refresh');
    expect(rescueRefusal({ code: 'secrets_unread' }).key).toBe('pw_err_secrets_unread');
    expect(rescueRefusal({ code: 'vault_unsupported' }).key).toBe('pw_err_vault_unsupported');
    expect(rescueRefusal({ code: 'other', message: ERR_WRONG }).key).toBe('lock_rescue_err_wrong');
    expect(rescueRefusal({ code: 'other', message: ERR_NOTHING_WAITS }).then).toBe('refresh');
    // The key row came by sync between the judgement and the write: said in words, the status read again.
    expect(rescueRefusal({ code: 'other', message: ERR_KEYS_CHANGED })).toEqual({ key: 'pw_err_keys_changed', then: 'refresh' });
    // The wait is worded by formatError with its seconds.
    expect(rescueRefusal({ code: 'lock_wait', message: '30' }).key).toBeNull();
  });
});

describe('the lock whose recovery the Cloud holds', () => {
  it('offers no new key of its own', () => {
    expect(offersOwnRecoveryKey({ recoveryHeld: true, version: null })).toBe(false);
    expect(offersOwnRecoveryKey({ recoveryHeld: false, version: 1 })).toBe(true);
    expect(offersOwnRecoveryKey({ recoveryHeld: false, version: 2 })).toBe(false);
  });

  it('shows the card of the words of the Cloud when turning the lock on made no key', () => {
    expect(showsHeldCard({ recoveryHeld: true, madeKey: null, wasEnabled: false })).toBe(true);
    expect(showsHeldCard({ recoveryHeld: true, madeKey: null, wasEnabled: true })).toBe(false);
    expect(showsHeldCard({ recoveryHeld: true, madeKey: 'a b', wasEnabled: false })).toBe(false);
    expect(showsHeldCard({ recoveryHeld: false, madeKey: null, wasEnabled: false })).toBe(false);
  });
});

describe('the reset of the vault', () => {
  const base = { hasReset: true, vault: 'mismatch', secretsUnread: true };
  it('is offered with unread secrets when it carries them, never over a newer vault', () => {
    expect(offersVaultReset(base)).toBe(false);
    expect(offersVaultReset({ ...base, resetCarries: true })).toBe(true);
    expect(offersVaultReset({ ...base, resetCarries: true, unsupported: true })).toBe(false);
  });
});

describe('what the give-up says goes', () => {
  // As the modules give them: the messenger, Communities and Cloud (their own tests check the boxes against Rust).
  const note = (key: string) => key as Key;
  const messenger: Pick<ModuleDef, 'vaultBoxes' | 'vaultResetNote'> = { vaultBoxes: ['messenger'], vaultResetNote: () => [note('pw_reset_confirm_messenger')] };
  const communities: Pick<ModuleDef, 'vaultBoxes' | 'vaultResetNote'> = { vaultBoxes: ['communities'], vaultResetNote: note('chan_vault_gone') };
  const cloud: Pick<ModuleDef, 'vaultBoxes' | 'vaultResetNote'> = {
    vaultBoxes: ['cloud', 'recovery_shares'],
    vaultResetNote: (lost) => lost.map((b) => note(b === 'cloud' ? 'cloud_vault_gone_words' : 'cloud_vault_gone_shares')),
  };
  // Chat switched off keeps its box, and Communities and Cloud go off with it: the notes come from every module of
  // the product, never from the active ones alone.
  const product = { modules: [messenger, communities, cloud], active: [] };

  it('names the modules of the product whose boxes lose values, switched on or off', () => {
    expect(giveUpNotes(product, ['messenger', 'communities', 'cloud', 'recovery_shares'])).toEqual([
      'pw_reset_confirm_messenger',
      'chan_vault_gone',
      'cloud_vault_gone_words',
      'cloud_vault_gone_shares',
    ]);
  });

  it('names nothing of a module whose boxes keep their values: what the key at hand reads stays', () => {
    expect(giveUpNotes(product, [])).toEqual([]);
    expect(giveUpNotes(product, ['communities'])).toEqual(['chan_vault_gone']);
    expect(giveUpNotes(product, ['recovery_shares'])).toEqual(['cloud_vault_gone_shares']);
    expect(giveUpNotes(product, ['cloud', 'messenger'])).toEqual(['pw_reset_confirm_messenger', 'cloud_vault_gone_words']);
  });

  it('mirrors the boxes the status of crates/lock names', () => {
    const lib = readFileSync(new URL('../../../../../crates/lock/src/lib.rs', import.meta.url), 'utf8');
    expect(lib).toContain('pub give_up_boxes: Vec<String>,');
    // The box of the messenger, as its module names it (its own test reads the module) and as Rust keeps it.
    const commands = readFileSync(new URL('../../../../../crates/messenger-app/src/commands/mod.rs', import.meta.url), 'utf8');
    expect(commands).toContain('pub(crate) const SECRET_BOX: &str = "messenger";');
  });
});
