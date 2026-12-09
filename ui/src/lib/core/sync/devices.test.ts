// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { api, mockCommand, type StorageDevice } from '$lib/core/api';
import { ERR_SYNC_RUNNING } from '$lib/core/join-error';
import {
  CONFIRM_OTHER_HREF, CONFIRM_THIS_HREF, canRemove, confirmHref, deviceCount, deviceRows, forgetRefusalKey, holdsKey, keyChip, lastActive,
} from '$lib/core/sync/devices';

const dev = (over: Partial<StorageDevice>): StorageDevice => ({ id: 'abcdef1234567890', name: 'Phone', own: false, key: 'unknown', ...over });

describe('the rows of the list of devices', () => {
  it('hides a forgotten device, keeps carried data and an earlier record apart from devices', () => {
    const rows = deviceRows([
      dev({ id: 'c1', carried: true }),
      dev({ id: 'f1', forgotten: true }),
      dev({ id: 'e1', former_own: true }),
      dev({ id: 'd1' }),
      dev({ id: 'me', own: true }),
    ]);
    expect(rows.map((r) => [r.device.id, r.kind])).toEqual([['me', 'device'], ['d1', 'device'], ['e1', 'former'], ['c1', 'carried']]);
  });
  it('is empty for no list, and for an older host that knows none of the new fields', () => {
    expect(deviceRows(null)).toEqual([]);
    expect(deviceRows([{ id: 'x', name: 'Old', own: false }]).map((r) => r.kind)).toEqual(['device']);
  });
});

describe('how many devices the vault has', () => {
  it('counts the devices the rows show: not forgotten ones, carried data or earlier records', () => {
    expect(deviceCount([dev({ id: 'a', own: true }), dev({ id: 'b' }), dev({ id: 'c', forgotten: true }), dev({ id: 'd', carried: true }), dev({ id: 'e', former_own: true })])).toBe(2);
    expect(deviceCount(null)).toBe(0);
  });
});

describe('the chip and the last sign of life', () => {
  it('says confirmed, not confirmed or unknown by the key, unknown for an older host', () => {
    expect(keyChip(dev({ key: 'confirmed' }))).toEqual({ key: 'settings_sync_dev_key_confirmed', tone: 'ok' });
    expect(keyChip(dev({ key: 'unconfirmed' }))).toEqual({ key: 'settings_sync_dev_key_unconfirmed', tone: 'warn' });
    expect(keyChip(dev({ key: 'unknown' })).key).toBe('settings_sync_dev_key_unknown');
    expect(keyChip({ id: 'x', name: '', own: false }).key).toBe('settings_sync_dev_key_unknown');
  });
  it('takes the last write of the server, else the card, else nothing', () => {
    expect(lastActive(dev({ last_write_at: 200, card_at: 100 }))).toBe(200);
    expect(lastActive(dev({ last_write_at: null, card_at: 100 }))).toBe(100);
    expect(lastActive(dev({}))).toBeNull();
  });
});

describe('what may be done with a row', () => {
  const row = (d: Partial<StorageDevice>) => deviceRows([dev(d)])[0];
  it('removes every device but this one, one that holds the key, and carried data', () => {
    expect(canRemove(row({ key: 'unconfirmed' }))).toBe(true);
    expect(canRemove(row({ key: 'unknown' }))).toBe(true);
    expect(canRemove(row({ former_own: true }))).toBe(true);
    expect(canRemove(row({ own: true, key: 'unconfirmed' }))).toBe(false);
    expect(canRemove(row({ key: 'confirmed' }))).toBe(false);
    expect(holdsKey(row({ key: 'confirmed' }))).toBe(true);
    expect(canRemove(row({ carried: true }))).toBe(false);
  });
  it('confirms only a device that is not confirmed, by the link flow', () => {
    expect(confirmHref(row({ own: true, key: 'unconfirmed' }))).toBe(CONFIRM_THIS_HREF);
    expect(confirmHref(row({ key: 'unconfirmed' }))).toBe(CONFIRM_OTHER_HREF);
    expect(confirmHref(row({ key: 'confirmed' }))).toBeNull();
    expect(confirmHref(row({ key: 'unknown' }))).toBeNull();
  });
});

describe('the refusals of removing a device', () => {
  const sentence = (code: string, message = code) => forgetRefusalKey({ code, message });
  it('has a sentence for every word, as the code or as the text of the error', () => {
    expect(sentence('device_forget_unconfirmed')).toBe('settings_sync_dev_err_unconfirmed');
    expect(sentence('other', 'device_own')).toBe('settings_sync_dev_err_own');
    expect(sentence('device_not_listed')).toBe('settings_sync_dev_err_not_listed');
    expect(sentence('other', 'device_confirmed')).toBe('settings_sync_dev_err_confirmed');
    expect(sentence('sync_not_joined')).toBe('settings_sync_dev_err_not_joined');
    expect(sentence('other', 'vault_unreachable')).toBe('settings_sync_dev_err_unreachable');
    expect(sentence('other', 'update_required')).toBe('settings_sync_dev_err_update');
    expect(sentence('other', ERR_SYNC_RUNNING)).toBe('settings_sync_busy');
  });
  it('gives a word nobody wrote a sentence for the general one, never the developer text', () => {
    expect(sentence('other', 'something internal broke')).toBe('settings_sync_dev_err_other');
    expect(forgetRefusalKey('plain text')).toBe('settings_sync_dev_err_other');
    expect(forgetRefusalKey(null)).toBe('settings_sync_dev_err_other');
  });
});

describe('the calls of the list', () => {
  it('asks for fresh cards only when told to, and sends the word of the person with a removal', async () => {
    const seen: Array<[string, unknown]> = [];
    mockCommand('sync_status', (a: unknown) => { seen.push(['status', a]); return { storage_devices: [] }; });
    mockCommand('sync_device_forget', (a: unknown) => { seen.push(['forget', a]); return { storage_devices: [] }; });
    await api.sync.status();
    await api.sync.status(true);
    await api.sync.deviceForget('abc', true);
    expect(seen).toEqual([['status', undefined], ['status', { freshDevices: true }], ['forget', { id: 'abc', confirm: true }]]);
  });
});

describe('who asks for fresh cards', () => {
  const walk = (dir: string): string[] =>
    readdirSync(dir).flatMap((f) => {
      const p = join(dir, f);
      return statSync(p).isDirectory() ? (f === 'node_modules' ? [] : walk(p)) : /\.(svelte|ts)$/.test(f) && !f.endsWith('.test.ts') ? [p] : [];
    });
  it('is the screen of the device list only, once on opening; no other screen and no timer passes the flag', () => {
    const asking = walk(join(process.cwd(), 'src')).filter((p) => /sync\.status\(\s*true\s*\)/.test(readFileSync(p, 'utf8')));
    expect(asking.map((p) => p.split('/').pop())).toEqual(['DeviceList.svelte']);
    const list = readFileSync(asking[0], 'utf8');
    expect(list).not.toMatch(/setInterval|setTimeout/);
  });
});
