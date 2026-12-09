// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { locale } from './i18n';
import { lockWaitSeconds, passwordErrorKey } from './password-error';
import { formatError, unlockErrorText } from './utils';

describe('passwordErrorKey of the lock rescue', () => {
  it('words the codes of the rescue', () => {
    expect(passwordErrorKey({ code: 'secrets_unread' })).toBe('pw_err_secrets_unread');
    expect(passwordErrorKey({ code: 'vault_unsupported' })).toBe('pw_err_vault_unsupported');
    expect(passwordErrorKey({ code: 'recovery_unused' })).toBe('pw_err_recovery_unused');
    expect(passwordErrorKey({ code: 'vault_opened' })).toBe('pw_err_vault_opened');
    expect(passwordErrorKey({ code: 'recovery_held' })).toBe('lock_err_recovery_held');
  });
});

describe('passwordErrorKey', () => {
  it('gives words to an entry the vault key changed under while it was saved', () => {
    expect(passwordErrorKey({ code: 'key_changed' })).toBe('pw_err_key_changed');
    const source = readFileSync(new URL('../../../../crates/core/src/error.rs', import.meta.url), 'utf8');
    expect(source).toContain('(AppError::KeyChanged, json!({ "code": "key_changed" }))');
  });

  it('keeps the codes it knew and leaves the rest', () => {
    expect(passwordErrorKey({ code: 'vault_locked' })).toBe('pw_err_locked');
    expect(passwordErrorKey({ code: 'decrypt_failed' })).toBe('pw_err_decrypt');
    expect(passwordErrorKey({ code: 'other', message: 'the vault key changed' })).toBeNull();
    expect(passwordErrorKey(null)).toBeNull();
  });

  it('leaves the wait after wrong secrets to formatError, which fills its seconds', () => {
    locale.set('en');
    // No key without its `{n}`: the callers that show `$t(key)` get the text of formatError.
    expect(passwordErrorKey({ code: 'lock_wait', message: '30' })).toBeNull();
    expect(lockWaitSeconds({ code: 'lock_wait', message: '30' })).toBe('30');
    expect(lockWaitSeconds({ code: 'lock_wait' })).toBe('1');
    expect(lockWaitSeconds({ code: 'other', message: '30' })).toBeNull();
    expect(formatError({ code: 'lock_wait', message: '30' })).toBe('Too many attempts. Try again in 30 s.');
    // The right secret during a wait is not «wrong», and a wrong one still is.
    expect(unlockErrorText({ code: 'lock_wait', message: '900' })).toBe('Too many attempts. Try again in 900 s.');
    expect(unlockErrorText({ code: 'other', message: 'Wrong password' })).toBe('Wrong PIN or password');
    expect(unlockErrorText(new Error('x'))).toBe('Wrong PIN or password');
    locale.set('ru');
    expect(formatError({ code: 'lock_wait', message: '5' })).toBe('Слишком много попыток. Попробуйте через 5 с.');
    locale.set('en');
    const source = readFileSync(new URL('../../../../crates/core/src/error.rs', import.meta.url), 'utf8');
    expect(source).toContain('json!({ "code": "lock_wait", "message": "30" })');
    // A refusal of the module Cloud carries the same code and number (`seams::lock_confirm`).
    expect(formatError({ code: 'lock_wait', message: '60', request_id: null })).toBe('Too many attempts. Try again in 60 s.');
  });
});

describe('formatError', () => {
  it('gives the words of an error that carries only its code', () => {
    locale.set('en');
    // The demo seed of the settings shows what formatError gives.
    expect(formatError({ code: 'key_changed' })).toBe('The vault key changed while saving. Save again.');
    expect(formatError({ code: 'vault_locked' })).toBe('The vault is locked.');
    expect(formatError({ code: 'db', message: 'disk full' })).toBe('disk full');
    expect(formatError('boom')).toBe('boom');
  });
});
