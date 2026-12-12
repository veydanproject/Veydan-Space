// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The reminder of the re-encryption of a vault made before 5.3.0 (row 233 of §11 of internal/pq-plan.md).

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockCommand, type StorageDevice } from '$lib/core/api';
import { registry } from '$lib/core/registry';
import type { CloudVaultMove, CloudVaultStatus } from '$lib/cloud/api';
import { translations } from '$lib/cloud/i18n';
import {
  MOVE_HREF, devicesState, followsMove, moveBusy, moveReminder, readMoveReminderOnce, reminderOf, stopMoveReminder, versionOf,
} from '$lib/cloud/moveReminder.svelte';
import { common } from '$lib/cloud/entry/common';

const status = (over: Partial<CloudVaultStatus> = {}): CloudVaultStatus => ({
  storage: 'cloud', vault: 'v1', opens: true, why_not: null, closed: false, exposed: ['passphrase_v1'], generation: 1, since: 1, move: null,
  old_left: false, server_ready: true, warning: 'vault_v1', remedy: 'recreate', ...over,
});
const move = (over: Partial<CloudVaultMove> = {}): CloudVaultMove => ({ stage: 'carrying', done: 3, total: 10, paused: null, elsewhere: false, delete_at: null, ...over });
const device = (id: string, over: Partial<StorageDevice> = {}): StorageDevice => ({ id, name: '', own: false, key: 'confirmed', ...over });

afterEach(() => stopMoveReminder());

describe('whether the settings remind of the re-encryption', () => {
  it('remind of a vault made before 5.3.0 where this device can start it', () => {
    expect(reminderOf(status())).toBe('recreate');
    expect(reminderOf(status({ vault: 'rewrapped', warning: 'vault_rewrapped', exposed: ['rewrapped_only'] }))).toBe('recreate');
  });

  it('send to new words first, or say they are issued on the device that keeps the 12 words (row 230)', () => {
    expect(reminderOf(status({ remedy: 'reissue_words' }))).toBe('words');
    expect(reminderOf(status({ remedy: 'reissue_words_elsewhere' }))).toBe('words_elsewhere');
  });

  it('say the four steps of the trusted people in place of new words or the re-encryption, not the last one (№12)', () => {
    expect(reminderOf(status({ remedy: 'reissue_words', trusted_step: 1 }))).toBe('steps');
    expect(reminderOf(status({ remedy: 'reissue_words', trusted_step: 2 }))).toBe('steps');
    expect(reminderOf(status({ remedy: 'recreate', trusted_step: 3 }))).toBe('steps');
    expect(reminderOf(status({ remedy: 'recreate' }))).toBe('recreate');
    // Closed: the card says the last step; the settings do not call for it.
    expect(reminderOf(status({ vault: 'v2', closed: true, exposed: [], warning: null, remedy: null, trusted_step: 4 }))).toBeNull();
    // Not while a re-encryption runs.
    expect(reminderOf(status({ remedy: 'recreate', trusted_step: 3, move: move({ stage: 'carrying' }) }))).toBeNull();
    const reminder = readFileSync(new URL('./VaultReminder.svelte', import.meta.url), 'utf8');
    expect(reminder).toContain('<TrustedSteps {step} ongo={() => goto(HREFS[stepWay(step)])} />');
    expect(reminder).toContain('trustees: TRUSTEES_HREF, words: WORDS_HREF, recreate: MOVE_HREF');
  });

  it('say nothing where this device can do nothing: to be confirmed first, or no remedy', () => {
    expect(reminderOf(status({ remedy: 'confirm_device' }))).toBeNull();
    expect(reminderOf(status({ remedy: null }))).toBeNull();
  });

  it('say nothing of a vault made since, closed, of the person\'s own, refused, or none', () => {
    expect(reminderOf(status({ vault: 'v2', closed: true, exposed: [], warning: null, remedy: null }))).toBeNull();
    // A vault made since that another way exposes says its own reasons on the card: not the move to the protection.
    expect(reminderOf(status({ vault: 'v2', warning: 'vault_exposed', exposed: ['escrow_shares'], remedy: 'reissue_words' }))).toBeNull();
    expect(reminderOf(status({ storage: 'own', vault: 'own' }))).toBeNull();
    expect(reminderOf(status({ why_not: 'moved' }))).toBeNull();
    expect(reminderOf(null)).toBeNull();
  });

  it('say nothing while a re-encryption runs here or elsewhere, or a start here reads the vault', () => {
    for (const stage of ['made', 'carrying', 'switched', 'deleting'] as const) {
      expect(moveBusy(status({ move: move({ stage }) })), stage).toBe(true);
      expect(reminderOf(status({ move: move({ stage }) })), stage).toBeNull();
    }
    expect(reminderOf(status({ move: move({ stage: 'none', elsewhere: true }) }))).toBeNull();
    expect(reminderOf(status({ move: move({ stage: 'none', step: 'checking' }) }))).toBeNull();
    // A course that ended, or none of this device and none elsewhere, is in the way of nothing.
    expect(reminderOf(status({ move: move({ stage: 'ended' }) }))).toBe('recreate');
    expect(reminderOf(status({ move: move({ stage: 'none' }) }))).toBe('recreate');
  });
});

describe('the versions the cards of the devices name', () => {
  it('read the last word of the build', () => {
    expect(versionOf('Veydan Space 5.3.0')).toEqual([5, 3, 0]);
    expect(versionOf('space 5.3.0-rc.2')).toEqual([5, 3, 0]);
    expect(versionOf('Veydan Chat 12.0.1')).toEqual([12, 0, 1]);
    expect(versionOf('')).toBeNull();
    expect(versionOf(null)).toBeNull();
    expect(versionOf('Veydan Space')).toBeNull();
  });

  it('count 5.3.0 and later as updated, an older one or none as not', () => {
    for (const b of ['Veydan Space 5.3.0', 'Veydan Chat 5.3.0-rc.1', 'space 5.3.1', 'space 5.4.0', 'space 6.0.0']) expect(followsMove(b), b).toBe(true);
    for (const b of ['Veydan Space 5.2.5', 'space 4.9.9', 'space 5.2.10', '', null, undefined]) expect(followsMove(b), String(b)).toBe(false);
  });
});

describe('whether the other devices are updated', () => {
  it('names the devices whose card is older or absent; this one runs this app', () => {
    const list = [
      device('me', { own: true }),
      device('laptop', { name: 'Laptop', build: 'Veydan Space 5.3.0' }),
      device('phone', { name: 'Phone', build: 'Veydan Space 5.2.5' }),
      device('tablet', { build: null, key: 'unknown' }),
    ];
    const state = devicesState(list);
    expect(state?.all).toBe(false);
    expect(state && !state.all && state.behind.map((d) => d.id)).toEqual(['phone', 'tablet']);
  });

  it('counts no entry the person removed, no earlier record of this device and no carried data', () => {
    const list = [
      device('me', { own: true }),
      device('laptop', { build: 'Veydan Space 5.3.0' }),
      device('gone', { build: 'Veydan Space 5.2.0', forgotten: true, key: 'unknown' }),
      device('before', { former_own: true, key: 'unknown' }),
      device('carried', { carried: true, key: 'unknown' }),
    ];
    expect(devicesState(list)).toEqual({ all: true });
    expect(devicesState([device('me', { own: true })])).toEqual({ all: true });
  });

  it('says nothing while the list holds no device', () => {
    expect(devicesState([])).toBeNull();
    expect(devicesState(null)).toBeNull();
  });
});

describe('the notice of the module in the settings', () => {
  it('stands, with the dot on Settings, while the status kept asks for it, and goes with the course', () => {
    expect(common.settingsNotice?.shown()).toBe(false);
    moveReminder.note(status());
    expect(common.settingsNotice?.shown()).toBe(true);
    moveReminder.note(status({ move: move() }));
    expect(common.settingsNotice?.shown()).toBe(false);
    // A status nobody told leaves what was known.
    moveReminder.note(null);
    expect(moveReminder.status?.move?.stage).toBe('carrying');
    stopMoveReminder();
    expect(moveReminder.status).toBeNull();
  });

  it('looks at the vault once in a run when the settings are opened before the module told anything', async () => {
    mockCommand('cloud_vault_status', status());
    common.settingsNotice?.seen?.();
    // seen() starts the read and does not wait for it: wait for the way it gives.
    await vi.waitFor(() => expect(moveReminder.way).toBe('recreate'));
    // Told since, or looked once already: no second look of the person's kind.
    mockCommand('cloud_vault_status', status({ remedy: null }));
    moveReminder.status = null;
    await readMoveReminderOnce();
    expect(moveReminder.status).toBeNull();
  });

  it('is one the registry gives the settings only while the module is on', () => {
    moveReminder.note(status());
    const on = registry.active.some((m) => m.id === 'cloud');
    // Space and Chat carry the module, on by default.
    expect(on).toBe(registry.has('cloud'));
    expect(registry.settingsAttention()).toBe(on);
    expect(registry.settingsNotices().length).toBe(on ? 1 : 0);
  });

  it('leads to the card of the vault, which asks the confirmation itself: one way to start', () => {
    expect(MOVE_HREF).toBe('/cloud?section=sync-vault&start=1');
    const body = readFileSync(new URL('./CloudBody.svelte', import.meta.url), 'utf8');
    expect(body).toContain("'sync-vault': 'sync'");
    expect(body).toMatch(/startMove = section === 'sync-vault' && query\.get\('start'\) === '1'/);
    const card = readFileSync(new URL('./VaultCard.svelte', import.meta.url), 'utf8');
    expect(card).toMatch(/if \(!askStart \|\| started \|\| !fresh \|\| !visible \|\| busy \|\| !status \|\| !canRecreate\(status\)\) return;/);
    expect(card).toContain('untrack(() => void recreate())');
    const reminder = readFileSync(new URL('./VaultReminder.svelte', import.meta.url), 'utf8');
    expect(reminder).not.toContain('vaultMoveStart');
  });

  it('says the vault «сейф» in Russian and keeps the names of the devices in its line', () => {
    for (const key of ['cloud_move_left', 'cloud_move_all_updated'] as const) expect(translations.ru[key]).toContain('сейф');
    for (const key of ['cloud_move_left', 'cloud_move_all_updated', 'cloud_move_update_first'] as const) expect(translations.ru[key]).not.toContain('хранилищ');
    expect(translations.en.cloud_move_update_first).toContain('{names}');
    expect(translations.ru.cloud_move_update_first).toContain('{names}');
  });
});
