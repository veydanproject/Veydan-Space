// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readdirSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { vaultResetNotes } from '$lib/core/module';
import { translations } from '../i18n';
import { common } from './common';

describe('what giving up what is closed says the channels lose', () => {
  it('is the note of the module: the keys of channels kept under the lock go with it', () => {
    expect(vaultResetNotes(common)).toEqual(['chan_vault_gone']);
    // Said only while the box of the channels would lose values.
    expect(vaultResetNotes(common, ['communities'])).toEqual(['chan_vault_gone']);
    expect(vaultResetNotes(common, ['messenger', 'cloud'])).toEqual([]);
    expect(common.vaultBoxes).toEqual(['communities']);
    const state = readFileSync(new URL('../../../../../crates/communities/src/state.rs', import.meta.url), 'utf8');
    expect(state).toContain('const SECRET_BOX: &str = "communities";');
    expect(translations.en.chan_vault_gone).toMatch(/keeper/);
    expect(translations.ru.chan_vault_gone).toMatch(/хранител/);
  });

  // The words of the keeper change beside it on another branch: the note is the first key everywhere.
  it('is the first key of the dictionary and of every language', () => {
    expect(Object.keys(translations.en)[0]).toBe('chan_vault_gone');
    expect(Object.keys(translations.ru)[0]).toBe('chan_vault_gone');
    const dir = new URL('../locales/', import.meta.url);
    const files = readdirSync(dir).filter((f) => f.endsWith('.json'));
    expect(files.length).toBe(13);
    for (const f of files) {
      const desktop = JSON.parse(readFileSync(new URL(f, dir), 'utf8')).desktop as Record<string, string>;
      expect(Object.keys(desktop)[0], f).toBe('chan_vault_gone');
    }
  });
});
