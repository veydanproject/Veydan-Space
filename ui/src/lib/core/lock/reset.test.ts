// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';
import { keepsKeys, resetConfirmKeys, resetIfStillMismatched, resetReady, type ResetStatus } from './reset';
import { ERR_KEYS_CHANGED, ERR_NO_VAULT, ERR_NOT_MISMATCH, passwordErrorKey } from '$lib/core/password-error';
import { formatError } from '$lib/core/utils';
import { dictionary } from '$lib/core/i18n';
import formSource from './LockSetupForm.svelte?raw';
import rescueSource from './LockRescue.svelte?raw';

const mismatch: ResetStatus = { vault: 'mismatch', secrets_unread: false, reset_carries: false, unsupported: false };

describe('the confirmation of the reset of the vault', () => {
  it('says what goes and what stays, and names no module loss: the reset carries the keys of the modules', () => {
    expect(resetConfirmKeys(false)).toEqual(['pw_reset_confirm']);
    expect(resetConfirmKeys(true)).toEqual(['pw_reset_confirm', 'pw_reset_keeps_keys']);
    for (const keys of [resetConfirmKeys(false), resetConfirmKeys(true)]) {
      expect(keys).not.toContain('pw_reset_confirm_messenger');
      expect(keys.filter((k) => k.startsWith('msg_') || k.startsWith('chan_') || k.startsWith('cloud_'))).toEqual([]);
    }
  });

  it('no longer says every saved password goes', () => {
    expect(dictionary.en.pw_reset_confirm).not.toMatch(/every/i);
    expect(dictionary.ru.pw_reset_confirm).not.toMatch(/(^|\s)все\s/i);
  });

  // The passwords sync their deletes and the new key row syncs: what the reset deletes goes from every device.
  it('says the passwords it deletes go from every device, and what to try before', () => {
    expect(dictionary.en.pw_reset_confirm).toMatch(/on all your devices, not only here/);
    expect(dictionary.ru.pw_reset_confirm).toMatch(/на всех ваших устройствах, а не только здесь/);
    expect(dictionary.en.pw_reset_confirm).toMatch(/other device.*seed phrase or recovery code/);
    expect(dictionary.ru.pw_reset_confirm).toMatch(/другом вашем устройстве.*сид-фразу либо код восстановления/);
    const pass = readFileSync(new URL('../../../../../crates/pass/src/lib.rs', import.meta.url), 'utf8');
    expect(pass).toMatch(/TableSpec::plain\(\s*"password",\s*"passwords"/);
  });

  it('says the other keys stay where a module of the product keeps them, switched on or off', () => {
    expect(keepsKeys({ modules: [{}, { vaultBoxes: ['messenger'] }] })).toBe(true);
    expect(keepsKeys({ modules: [{}, { vaultBoxes: [] }] })).toBe(false);
    expect(formSource).toContain('resetConfirmKeys(keepsKeys(registry))');
  });

  it('is built by the form from those keys, not from the module notes', () => {
    expect(formSource).toContain('resetConfirmKeys(keepsKeys(registry))');
    expect(formSource).not.toContain('flatMap(vaultResetNotes)');
    expect(formSource).toContain('resetIfStillMismatched(');
  });
});

describe('the recovery key before a reset', () => {
  it('is asked for as the give-up asks: the reset waits for the word that it is not to be had', () => {
    expect(resetReady({ current: '', asksRecovery: false, saidNoRecovery: false })).toBe(false);
    expect(resetReady({ current: '1357', asksRecovery: false, saidNoRecovery: false })).toBe(true);
    expect(resetReady({ current: '1357', asksRecovery: true, saidNoRecovery: false })).toBe(false);
    expect(resetReady({ current: '1357', asksRecovery: true, saidNoRecovery: true })).toBe(true);
  });

  it('goes with the word to the command, whose refusal is said in words', () => {
    expect(formSource).toContain('asksRecoveryFirst(appLock.status)');
    expect(rescueSource).toContain('asksRecoveryFirst(status)');
    expect(formSource).toContain('bind:checked={saidNoRecovery}');
    expect(formSource).toContain("$t('pw_reset_recovery')");
    expect(formSource).toContain('vaultReset(current, saidNoRecovery)');
    const passApi = readFileSync(new URL('../../pass/api.ts', import.meta.url), 'utf8');
    expect(passApi).toContain("call<void>('password_vault_reset', { password, recoveryUnused })");
    const command = readFileSync(new URL('../../../../../crates/pass/src/passwords.rs', import.meta.url), 'utf8');
    expect(command).toMatch(/pub async fn password_vault_reset<R: tauri::Runtime>\(\s*password: String,\s*recovery_unused: Option<bool>,/);
    expect(passwordErrorKey({ code: 'recovery_unused' })).toBe('pw_err_recovery_unused');
  });

  // The person reads the form unlocked, and the recovery key is used on the lock screen: the form says how to get
  // there and locks on a press — the phone has no other way to lock but the timeout.
  it('says how to reach the lock screen, offers to lock now, and says the new PIN becomes the lock everywhere', () => {
    expect(formSource).toMatch(/\{#if asksRecovery\}\s*<span class="carries">\{\$t\('pw_reset_recovery'\)\}<\/span>[\s\S]*?onclick=\{lockNow\}>\{\$t\('cmd_app_lock'\)\}/);
    expect(formSource).toContain('const lockNow = () => run(() => appLock.lock());');
    expect(dictionary.en.pw_reset_recovery).toMatch(/lock the app/);
    expect(dictionary.ru.pw_reset_recovery).toMatch(/заблокируйте приложение/);
    expect(dictionary.en.pw_reset_recovery).toMatch(/Forgot PIN or password\?/);
    expect(dictionary.ru.pw_reset_recovery).toContain(dictionary.ru.lock_forgot);
    // The lock lives in the key row alone, and the recovery writes its new lock there: the row syncs.
    expect(dictionary.en.pw_reset_recovery).toMatch(/lock on your other devices too/);
    expect(dictionary.ru.pw_reset_recovery).toMatch(/и на других ваших устройствах/);
  });
});

describe('the reset once the person said yes', () => {
  it('reads the status again and resets while the vault is still a mismatch', async () => {
    const order: string[] = [];
    const reset = vi.fn(async () => void order.push('reset'));
    const done = await resetIfStillMismatched({
      confirm: async () => (order.push('confirm'), true),
      status: async () => (order.push('status'), mismatch),
      hasReset: true,
      reset,
    });
    expect(done).toBe('reset');
    expect(order).toEqual(['confirm', 'status', 'reset']);
  });

  it('does nothing when the vault opened while the dialog was up', async () => {
    const reset = vi.fn(async () => {});
    for (const vault of ['ok', 'none'] as const) {
      const done = await resetIfStillMismatched({ confirm: async () => true, status: async () => ({ ...mismatch, vault }), hasReset: true, reset });
      expect(done, vault).toBe('not_offered');
    }
    expect(reset).not.toHaveBeenCalled();
  });

  it('does nothing when the reset would no longer be offered: something unread it would lose, a newer app', async () => {
    const reset = vi.fn(async () => {});
    expect(await resetIfStillMismatched({ confirm: async () => true, status: async () => ({ ...mismatch, secrets_unread: true }), hasReset: true, reset })).toBe('not_offered');
    expect(await resetIfStillMismatched({ confirm: async () => true, status: async () => ({ ...mismatch, unsupported: true }), hasReset: true, reset })).toBe('not_offered');
    expect(reset).not.toHaveBeenCalled();
    // What a key at hand reads moves to the new key: offered though something is unread.
    expect(await resetIfStillMismatched({ confirm: async () => true, status: async () => ({ ...mismatch, secrets_unread: true, reset_carries: true }), hasReset: true, reset })).toBe('reset');
  });

  it('reads nothing and resets nothing when the person said no', async () => {
    const status = vi.fn(async () => mismatch);
    const reset = vi.fn(async () => {});
    expect(await resetIfStillMismatched({ confirm: async () => false, status, hasReset: true, reset })).toBe('cancelled');
    expect(status).not.toHaveBeenCalled();
    expect(reset).not.toHaveBeenCalled();
  });
});

describe('the refusal of a reset of a vault the lock opens', () => {
  it('mirrors the text of crates/lock', () => {
    const vault = readFileSync(new URL('../../../../../crates/lock/src/vault.rs', import.meta.url), 'utf8');
    const stated = /pub const ERR_NOT_MISMATCH: &str =\s*"([^"]*)";/.exec(vault);
    expect(stated?.[1]).toBe(ERR_NOT_MISMATCH);
  });

  it('mirrors the text of crates/lock for a device with no key row, which has its own words', () => {
    const vault = readFileSync(new URL('../../../../../crates/lock/src/vault.rs', import.meta.url), 'utf8');
    const stated = /pub const ERR_NO_VAULT: &str =\s*"([^"]*)";/.exec(vault);
    expect(stated?.[1]).toBe(ERR_NO_VAULT);
    expect(passwordErrorKey({ code: 'other', message: ERR_NO_VAULT })).toBe('pw_err_no_vault');
    expect(formatError({ code: 'other', message: ERR_NO_VAULT })).not.toContain(ERR_NO_VAULT);
    expect(dictionary.en.pw_err_no_vault).not.toMatch(/opens/);
  });

  it('says the keys changed meanwhile in words: mirrored, never the raw text', () => {
    const vault = readFileSync(new URL('../../../../../crates/lock/src/vault.rs', import.meta.url), 'utf8');
    const stated = /pub\(crate\) const ERR_KEYS_CHANGED: &str =\s*"([^"]*)";/.exec(vault);
    expect(stated?.[1]).toBe(ERR_KEYS_CHANGED);
    expect(passwordErrorKey({ code: 'other', message: ERR_KEYS_CHANGED })).toBe('pw_err_keys_changed');
    expect(formatError({ code: 'other', message: ERR_KEYS_CHANGED })).not.toContain(ERR_KEYS_CHANGED);
    expect(dictionary.en.pw_err_keys_changed).toMatch(/try again/i);
    expect(dictionary.ru.pw_err_keys_changed).toMatch(/ещё раз/);
  });

  it('is said in words, never as the raw text', () => {
    const e = { code: 'other', message: ERR_NOT_MISMATCH };
    expect(passwordErrorKey(e)).toBe('pw_err_not_mismatch');
    expect(formatError(e)).not.toContain(ERR_NOT_MISMATCH);
    expect(passwordErrorKey({ code: 'other', message: 'something else' })).toBeNull();
    expect(passwordErrorKey({ code: 'db', message: ERR_NOT_MISMATCH })).toBeNull();
  });
});

describe('giving up what is closed', () => {
  it('shows the notes of the modules of the product whose boxes the lock says lose values', () => {
    expect(rescueSource).toContain('giveUpNotes(registry, status.give_up_boxes)');
    expect(rescueSource).not.toContain('registry.active');
    expect(rescueSource).toMatch(/\{#each losses as key \(key\)\}/);
  });

  it('no longer names the messenger in its own sentence: its note says it', () => {
    expect(dictionary.en.lock_giveup_text).not.toMatch(/messenger|chat/i);
    expect(dictionary.ru.lock_giveup_text).not.toMatch(/мессенджер|чат/i);
  });
});
