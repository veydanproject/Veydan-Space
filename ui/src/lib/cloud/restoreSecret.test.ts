// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import secretSource from './RestoreSecret.svelte?raw';
import { emptySecretState, restoreSecretOf } from './restoreSecret';

describe('the secret of the lock in a restore', () => {
  it('takes the one remembered as it is, a PIN by its digits', () => {
    const s = emptySecretState();
    expect(s.mode).toBe('old');
    expect(restoreSecretOf(s)).toBeNull();
    expect(restoreSecretOf({ ...s, old: ' 4821 ' })).toEqual({ password: '4821', kind: 'pin', hint: null, old: true });
    expect(restoreSecretOf({ ...s, old: 'long words' })?.kind).toBe('password');
  });

  it('takes a new one only when it is a secret the lock accepts', () => {
    const s = { ...emptySecretState(), mode: 'new' as const };
    expect(restoreSecretOf({ ...s, password: '4821', confirm: '4822' })).toBeNull();
    expect(restoreSecretOf({ ...s, password: '4821', confirm: '4821', hint: ' cat ' })).toEqual({ password: '4821', kind: 'pin', hint: 'cat', old: false });
  });

  it('says before the restore that a new one replaces the old on every device of the account (QA 2026-12-10, N4)', () => {
    const shown = secretSource.indexOf("$t('cloud_restore_lock_new_all')");
    expect(shown).toBeGreaterThan(secretSource.indexOf('{:else}'));
    expect(shown).toBeLessThan(secretSource.indexOf('<LockSecretFields'));
  });
});
