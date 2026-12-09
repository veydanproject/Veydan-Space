// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { vaultResetNotes } from '$lib/core/module';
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
