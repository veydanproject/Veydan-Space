// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import type { AccountSwitch } from '$lib/core/api';
import { SWITCHING, isRefusal, joinsByItself, stepOwed, switchId, whileSwitching } from './accountSwitch';

const sw = (step: string | null, at = 5): AccountSwitch => ({ account: 'bb', at, forgot: { removed: 3, kept: 2 }, step, tried: 0 });

describe('another account on this device', () => {
  it('names the word of crates/sync-host/src/switch.rs and of the escrow', () => {
    const source = readFileSync(new URL('../../../../../crates/sync-host/src/switch.rs', import.meta.url), 'utf8');
    expect(source).toContain(`pub const WORD_SWITCHING: &str = ${JSON.stringify(SWITCHING)};`);
    // The refusal of the removal of a key, named by the messenger UI (identity/unsynced.ts), which reads no files.
    expect(source).toContain('pub const WORD_UNSYNCED: &str = "sync_account_unsynced";');
    // The event of progress the same UI follows while the last sync before the removal runs.
    const host = readFileSync(new URL('../../../../../crates/sync-host/src/lib.rs', import.meta.url), 'utf8');
    expect(host).toContain('pub const EVENT_PROGRESS: &str = "sync://progress";');
    // The counts the same UI asks before the key goes (`UnsyncedCounts` of messenger/api.ts; QA 2026-12-10 round 3,
    // F-2): the command the shell routes, and the fields it answers.
    const shell = readFileSync(new URL('../../../../../crates/shell/src/commands/mod.rs', import.meta.url), 'utf8');
    expect(shell).toContain('veydan_sync_host::commands::sync_unsynced_counts');
    for (const field of ['pub erases: bool', 'pub last_sync: bool', 'pub items: std::collections::BTreeMap<String, usize>']) {
      expect(source).toContain(field);
    }
    const escrow = readFileSync(new URL('../../../../../crates/cloud/src/escrow.rs', import.meta.url), 'utf8');
    expect(escrow).toContain('pub const ACCOUNT_SWITCHING: &str = veydan_sync_host::switch::WORD_SWITCHING;');
  });

  it('tells a refusal by its code or by the head of its text', () => {
    // One of the module cloud: the word as its code; one of the host: `other` with the word first.
    expect(isRefusal({ code: SWITCHING, message: 'not yet' }, SWITCHING)).toBe(true);
    expect(isRefusal({ code: 'other', message: `${SWITCHING}: the sync vault of this device is not yet the one of this account` }, SWITCHING)).toBe(true);
    expect(isRefusal(`${SWITCHING}: not yet`, SWITCHING)).toBe(true);
    expect(isRefusal({ code: 'other', message: 'storage: offline' }, SWITCHING)).toBe(false);
    expect(isRefusal(null, SWITCHING)).toBe(false);
  });

  it('shows the step of sync once for a switch that waits for the person', () => {
    expect(stepOwed(sw('no_vault'), null)).toBe(true);
    expect(stepOwed(sw('no_vault'), switchId(sw('no_vault')))).toBe(false);
    // Another switch later is shown again.
    expect(stepOwed(sw('no_account', 9), switchId(sw('no_vault')))).toBe(true);
    // The device joins by itself: nothing to show.
    expect(stepOwed(sw(null), null)).toBe(false);
    expect(stepOwed(null, null)).toBe(false);
    expect(stepOwed(undefined, null)).toBe(false);
  });

  it('asks again while the switch is under way, and gives up after the tries', async () => {
    const waits: number[] = [];
    const wait = async (ms: number) => void waits.push(ms);
    let calls = 0;
    const settles = () => (++calls < 3 ? Promise.reject({ code: SWITCHING, message: 'not yet' }) : Promise.resolve('words'));
    await expect(whileSwitching(settles, 12, 10, wait)).resolves.toBe('words');
    expect([calls, waits]).toEqual([3, [10, 10]]);

    calls = 0;
    const never = () => (calls++, Promise.reject({ code: SWITCHING, message: 'not yet' }));
    await expect(whileSwitching(never, 3, 10, wait)).rejects.toMatchObject({ code: SWITCHING });
    expect(calls).toBe(3);

    calls = 0;
    const other = () => (calls++, Promise.reject({ code: 'locked', message: 'closed' }));
    await expect(whileSwitching(other, 3, 10, wait)).rejects.toMatchObject({ code: 'locked' });
    expect(calls).toBe(1);
  });
});

// QA 2026-12-10 round 3, W-2: an offline switch showed only «Not connected», as a device nobody would connect.
describe('a switch whose join waits for the connection', () => {
  it('is said to connect by itself while no step waits for the person, and not once joined', () => {
    expect(joinsByItself({ joined: false, account_switch: sw(null) })).toBe(true);
    expect(joinsByItself({ joined: false, account_switch: sw('no_vault') })).toBe(false);
    expect(joinsByItself({ joined: true, account_switch: sw(null) })).toBe(false);
    expect(joinsByItself({ joined: false, account_switch: null })).toBe(false);
    expect(joinsByItself({ joined: false })).toBe(false);
    expect(joinsByItself(null)).toBe(false);
  });

  it('is said on the rows of sync and on the screens of its settings', () => {
    for (const file of ['../mobile/SettingsPage.svelte', '../../cloud/AccountRows.svelte']) {
      const source = readFileSync(new URL(file, import.meta.url), 'utf8');
      expect(source, file).toContain("joinsByItself(sync) ? $t('settings_sync_switch_joins')");
    }
    for (const file of ['./SyncSettings.svelte', '../../../routes/(mobile)/settings/sync/+page.svelte']) {
      const source = readFileSync(new URL(file, import.meta.url), 'utf8');
      expect(source, file).toContain("joinsByItself(status)");
      expect(source, file).toContain("$t('settings_sync_switch_joins_text')");
    }
  });
});
