// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { locale, t } from '$lib/core/i18n';
import cardSource from './IdentityCard.svelte?raw';
import { SYNC_PROGRESS, UNSYNCED, isUnsynced, listOf, localNotice, readUnsynced, unsyncedCause } from './unsynced';

const unsynced = vi.fn();
vi.mock('../api', () => ({ messengerApi: { identity: { unsynced: () => unsynced() } } }));

describe('the removal of a key whose account did not sync last', () => {
  it('names the word of crates/sync-host/src/switch.rs (core/sync/accountSwitch.test.ts reads it there)', () => {
    expect(UNSYNCED).toBe('sync_account_unsynced');
  });

  it('follows the event of progress of crates/sync-host/src/lib.rs (core/sync/accountSwitch.test.ts reads it there)', () => {
    expect(SYNC_PROGRESS).toBe('sync://progress');
  });

  it('tells the refusal from any other', () => {
    expect(isUnsynced({ code: 'other', message: `${UNSYNCED}: the last sync did not end in time` })).toBe(true);
    expect(isUnsynced(`${UNSYNCED}: offline`)).toBe(true);
    expect(isUnsynced({ code: 'secrets_unread', message: 'a key of the vault was never read' })).toBe(false);
    expect(isUnsynced({ code: 'other', message: 'storage: offline' })).toBe(false);
    expect(isUnsynced(undefined)).toBe(false);
  });

  // QA 2026-12-10, F19: «cannot be reached» was said whatever the cause was.
  it('says why in words, never the text of the refusal', () => {
    const refused = (why: string) => ({ code: 'other', message: `${UNSYNCED}: ${why}` });
    expect(unsyncedCause(refused('the last sync did not end in time'))).toBe('msg_id_delete_unsynced_slow');
    expect(unsyncedCause(refused('a sync is running'))).toBe('msg_id_delete_unsynced_slow');
    expect(
      unsyncedCause(refused('storage: get: no host of Veydan Cloud answered (https://eu-1.example): error sending request')),
    ).toBe('msg_id_delete_unsynced_offline');
    expect(unsyncedCause(refused('auth: get: 403 Forbidden suspended: the account is suspended (request r1)'))).toBe(
      'settings_sync_err_denied',
    );
    expect(unsyncedCause(refused('storage: put: 403 Forbidden read_only: the plan ran out until=1767225600'))).toBe(
      'settings_sync_err_read_only',
    );
    expect(unsyncedCause(refused('quota: the pool files is full (10 of 10 bytes)'))).toBe('settings_sync_err_full');
    expect(unsyncedCause(refused('auth: locked: the lock is closed'))).toBe('settings_sync_err_locked');
    expect(unsyncedCause(refused('vault id mismatch'))).toBe('settings_sync_no_vault');
    expect(unsyncedCause(refused('auth: get: 403 Forbidden no_account (request r1)'))).toBe('settings_sync_err_no_account');
    expect(unsyncedCause(refused('disk: storage: the box is not writable'))).toBe('settings_sync_err_other');
    expect(unsyncedCause(refused('integrity: a broken file'))).toBe('settings_sync_err_other');
    expect(unsyncedCause(refused('the messenger has not started yet'))).toBe('settings_sync_err_other');
  });
});

// QA 2026-12-10 round 3, F-2: an account with an automatic Cloud Free account and sync never on lost its notes,
// passwords and 2FA to another key, and the panel said only «If this device syncs with Veydan Cloud…».
describe('what the device holds of the account that no vault holds', () => {
  const counts = (over: Partial<{ erases: boolean; last_sync: boolean; items: Record<string, number> }> = {}) => ({
    erases: true,
    last_sync: false,
    items: { note: 3, password: 5, totp: 2, workspace: 1, setting: 4 },
    ...over,
  });

  it('is said where another key erases it and no last sync carries it, naming notes, passwords and codes', () => {
    expect(localNotice(counts())).toEqual([
      { key: 'msg_id_local_notes', n: 3 },
      { key: 'msg_id_local_passwords', n: 5 },
      { key: 'msg_id_local_codes', n: 2 },
    ]);
    // Only what there is: the 2FA codes alone.
    expect(localNotice(counts({ items: { totp: 1, setting: 2 } }))).toEqual([{ key: 'msg_id_local_codes', n: 1 }]);
  });

  it('is not said where nothing of the person is left out, nothing erases it, or the last sync carries it', () => {
    // A workspace of the first start and the settings are no work of the person's to name.
    expect(localNotice(counts({ items: { workspace: 1, setting: 4, password_vault: 1 } }))).toBeNull();
    expect(localNotice(counts({ items: {} }))).toBeNull();
    // A storage of the person's own: another key takes nothing from the device (platform-spec 9.9, «Чего нет»).
    expect(localNotice(counts({ erases: false }))).toBeNull();
    // Sync on and bound: the removal syncs first, and what does not reach the vault is told after it (UNSYNCED).
    expect(localNotice(counts({ last_sync: true }))).toBeNull();
    expect(localNotice(null)).toBeNull();
  });

  it('reads the counts of sync_unsynced_counts, and nothing where they cannot be read', async () => {
    unsynced.mockResolvedValueOnce(counts());
    expect(await readUnsynced()).toEqual(counts());
    unsynced.mockRejectedValueOnce({ code: 'other', message: 'no sync here', request_id: null });
    expect(await readUnsynced()).toBeNull();
    // The browser demo answers nothing.
    unsynced.mockResolvedValueOnce(undefined);
    expect(await readUnsynced()).toBeNull();
  });

  it('names them in the way of the language, inside the one sentence of the panel', () => {
    for (const [lang, tag] of [['en', 'en-US'], ['ru', 'ru-RU']] as const) {
      locale.set(lang);
      const tr = get(t);
      const parts = localNotice(counts())!.map((p) => tr(p.key, { n: String(p.n) }));
      const what = listOf(parts, tag);
      for (const n of ['3', '5', '2']) expect(what, lang).toContain(n);
      const line = tr('msg_id_delete_local', { what });
      expect(line, lang).toContain(what);
      expect(line, lang).not.toContain('{');
    }
    locale.set('en');
    expect(listOf(['a: 1', 'b: 2'], 'en-US')).toBe('a: 1 and b: 2');
    expect(listOf(['заметок: 1', 'паролей: 2'], 'ru-RU')).toBe('заметок: 1 и паролей: 2');
  });

  it('is asked when the panel of the removal opens, and shown above its buttons', () => {
    expect(cardSource).toContain('readUnsynced().then(');
    expect(cardSource).toContain("$t('msg_id_delete_local', { what: localList })");
  });
});
