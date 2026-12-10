// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it } from 'vitest';
import type { TranslationKey } from '$lib/core/i18n';
import { setCloudSource, type CloudSource } from '$lib/core/sync/cloud';
import {
  cloudUnreached,
  ERR_JOIN_OWN_LOCK,
  ERR_NO_ATOMIC_MOVE,
  ERR_NO_HOST_ANSWERED,
  ERR_NO_CONDITIONAL_PUT,
  ERR_NO_VAULT,
  ERR_SYNC_RUNNING,
  ERR_VAULT_MISMATCH,
  ERR_VAULT_UNREAD,
  SWITCH_WAITS,
  SWITCH_WAITS_LOCKED,
  isNoVault,
  isVaultGone,
  joinErrorKey,
  joinFailureKey,
  lastErrorKey,
  storageAnswerKey,
  storageErrorKey,
  switchWaitsKey,
} from './join-error';

describe('joinErrorKey', () => {
  it('knows the text the lock crate refuses a join with', () => {
    const source = readFileSync(new URL('../../../../crates/lock/src/vault.rs', import.meta.url), 'utf8');
    expect(source).toContain(`pub const ERR_JOIN_OWN_LOCK: &str = ${JSON.stringify(ERR_JOIN_OWN_LOCK)};`);
  });

  it('translates only the refusal', () => {
    expect(joinErrorKey({ code: 'other', message: ERR_JOIN_OWN_LOCK })).toBe('settings_sync_join_own_lock');
    expect(joinErrorKey({ code: 'other', message: 'wrong passphrase' })).toBeNull();
    expect(joinErrorKey({ code: 'db', message: ERR_JOIN_OWN_LOCK })).toBeNull();
    expect(joinErrorKey('boom')).toBeNull();
    expect(joinErrorKey(null)).toBeNull();
  });

  it('gives the words of the wait when the storage of Veydan Cloud does not know the account yet', () => {
    const refusal = 'auth: get: 403 Forbidden no_account: the signer has no account of Veydan Cloud (request 0bc5)';
    expect(joinErrorKey({ code: 'other', message: refusal })).toBe('settings_sync_cloud_not_ready');
    expect(joinErrorKey({ code: 'other', message: 'auth: get: 403 Forbidden suspended' })).toBeNull();
  });

  it('says in words that the storage cannot make a write atomic or conditional', () => {
    expect(joinErrorKey({ code: 'other', message: `storage: ${ERR_NO_ATOMIC_MOVE}` })).toBe('settings_sync_storage_no_move');
    expect(joinErrorKey({ code: 'other', message: `storage: ${ERR_NO_CONDITIONAL_PUT}` })).toBe('settings_sync_storage_no_conditional');
    expect(joinErrorKey({ code: 'db', message: `storage: ${ERR_NO_ATOMIC_MOVE}` })).toBeNull();
  });

  it('gives the words of the wait when the vault does not read in full yet', () => {
    const source = readFileSync(new URL('../../../../crates/sync-host/src/join.rs', import.meta.url), 'utf8');
    expect(source).toContain(`pub const ERR_VAULT_UNREAD: &str = ${JSON.stringify(ERR_VAULT_UNREAD)};`);
    const refusal = `${ERR_VAULT_UNREAD}: storage: chunk devices/a1/log/00000003.bin listed but not readable`;
    expect(joinErrorKey({ code: 'other', message: refusal })).toBe('settings_sync_join_unread');
    // A restore of Veydan Cloud carries it as an error of the storage.
    expect(joinErrorKey({ code: 'storage', message: refusal })).toBe('settings_sync_join_unread');
    expect(joinErrorKey({ code: 'db', message: refusal })).toBeNull();
  });

  it('gives the words of the wait while a cycle holds the binding', () => {
    const source = readFileSync(new URL('../../../../crates/sync-host/src/join.rs', import.meta.url), 'utf8');
    expect(source).toContain(`pub const ERR_SYNC_RUNNING: &str = ${JSON.stringify(ERR_SYNC_RUNNING)};`);
    expect(joinErrorKey({ code: 'other', message: ERR_SYNC_RUNNING })).toBe('settings_sync_busy');
    expect(joinErrorKey({ code: 'db', message: ERR_SYNC_RUNNING })).toBeNull();
  });
});

// QA 2026-12-10, round 2, R2: offline, the step «Ваши данные уже в облаке» showed the text of the error with the hosts.
describe('Veydan Cloud not reached', () => {
  const offline = `storage: get: ${ERR_NO_HOST_ANSWERED} (https://eu-1-media.veydan.net/vault: transport: error sending request)`;

  it('knows the text the sync crate says no host answered with', () => {
    const source = readFileSync(new URL('../../../../crates/sync/src/storage_cloud.rs', import.meta.url), 'utf8');
    expect(source).toContain(`pub const NO_HOST_ANSWERED: &str = ${JSON.stringify(ERR_NO_HOST_ANSWERED)};`);
  });

  it('is told from a refusal: the way, never an answer', () => {
    expect(cloudUnreached({ code: 'other', message: offline })).toBe(true);
    expect(cloudUnreached({ code: 'storage', message: offline })).toBe(true);
    expect(cloudUnreached({ code: 'no_host', message: 'x' })).toBe(true);
    expect(cloudUnreached({ code: 'transport', message: 'x' })).toBe(true);
    expect(cloudUnreached(offline)).toBe(true);
    expect(cloudUnreached({ code: 'other', message: 'auth: get: 403 Forbidden no_account' })).toBe(false);
    expect(cloudUnreached({ code: 'storage', message: 'storage: put: 403 Forbidden read_only' })).toBe(false);
    expect(cloudUnreached(null)).toBe(false);
    expect(cloudUnreached(42)).toBe(false);
  });

  it('says a join that did not reach Veydan Cloud in words, never with the addresses of the hosts', () => {
    expect(joinErrorKey({ code: 'other', message: offline })).toBe('settings_sync_cloud_unreached');
    expect(joinFailureKey({ code: 'other', message: offline })).toBe('settings_sync_cloud_unreached');
    expect(joinFailureKey({ code: 'transport', message: 'https://cloud.example/v1: timed out' })).toBe('settings_sync_cloud_unreached');
  });

  it('gives every other failure of the step of the first start a sentence, never the text', () => {
    expect(joinFailureKey({ code: 'other', message: ERR_JOIN_OWN_LOCK })).toBe('settings_sync_join_own_lock');
    expect(joinFailureKey({ code: 'other', message: 'auth: get: 403 Forbidden suspended' })).toBe('settings_sync_err_denied');
    expect(joinFailureKey({ code: 'internal', message: 'https://eu-1.example: something new' })).toBe('settings_sync_dev_err_other');
    expect(joinFailureKey('boom')).toBe('settings_sync_dev_err_other');
  });

  it('is what the step of the first start shows', () => {
    const step = readFileSync(new URL('./onboarding/SyncStep.svelte', import.meta.url), 'utf8');
    expect(step).toContain('error = $t(joinFailureKey(e));');
    expect(step).not.toContain('formatError');
  });
});

describe('storageErrorKey', () => {
  it('knows the texts the sync crate refuses a storage with', () => {
    const source = readFileSync(new URL('../../../../crates/sync/src/storage.rs', import.meta.url), 'utf8').replace(/\s+/g, ' ');
    expect(source).toContain(`pub const ERR_NO_ATOMIC_MOVE: &str = ${JSON.stringify(ERR_NO_ATOMIC_MOVE)};`);
    expect(source).toContain(`pub const ERR_NO_CONDITIONAL_PUT: &str = ${JSON.stringify(ERR_NO_CONDITIONAL_PUT)};`);
  });

  it('reads the last error of the cycle', () => {
    expect(storageErrorKey(`storage: ${ERR_NO_CONDITIONAL_PUT}`)).toBe('settings_sync_storage_no_conditional');
    expect(storageErrorKey('storage: webdav put: 507 Insufficient Storage')).toBeNull();
    expect(storageErrorKey(null)).toBeNull();
    expect(storageErrorKey('')).toBeNull();
  });
});

describe('isNoVault', () => {
  it('knows the text the sync crate says a storage without a vault with', () => {
    const source = readFileSync(new URL('../../../../crates/sync/src/lib.rs', import.meta.url), 'utf8');
    expect(source).toContain(`#[error(${JSON.stringify(ERR_NO_VAULT)})]\n    NoVault,`);
  });

  it('reads an error of a command and the last error of the cycle', () => {
    expect(isNoVault({ code: 'other', message: ERR_NO_VAULT })).toBe(true);
    expect(isNoVault(ERR_NO_VAULT)).toBe(true);
    expect(isNoVault({ code: 'other', message: 'wrong passphrase' })).toBe(false);
    expect(isNoVault(null)).toBe(false);
    expect(isNoVault('')).toBe(false);
  });
});

describe('a refusal of the vault of Veydan Cloud', () => {
  const source: CloudSource = {
    status: async () => ({ configured: true, account: null, plan: null }),
    usage: async () => ({ pools: [], level: 0, profile_files_estimate: 0, on_cloud: false }),
    vaultWord: (e) => (JSON.stringify(e ?? '').includes('vault_needs_confirm') ? { code: 'vault_needs_confirm', key: 'cloud_w_vault_needs_confirm' as TranslationKey } : null),
  };
  afterEach(() => setCloudSource(null));

  it('is said in the sentence the module gives, never its code', () => {
    const refusal = { code: 'other', message: 'vault_needs_confirm: the account has a post-quantum secret this device does not hold: confirm the device first' };
    expect(joinErrorKey(refusal)).toBeNull();
    setCloudSource(source);
    expect(joinErrorKey(refusal)).toBe('cloud_w_vault_needs_confirm');
    expect(joinErrorKey({ code: 'other', message: ERR_JOIN_OWN_LOCK })).toBe('settings_sync_join_own_lock');
  });
});

// QA 2026-12-10, F11: the sync screen showed `auth: get: 403 Forbidden no_account: … (request …)` as it came.
describe('lastErrorKey', () => {
  it('knows the texts the sync crates say a storage answer with', () => {
    const sync = readFileSync(new URL('../../../../crates/sync/src/lib.rs', import.meta.url), 'utf8');
    expect(sync).toContain(`#[error(${JSON.stringify(ERR_VAULT_MISMATCH)})]\n    VaultMismatch,`);
    for (const head of ['storage: {0}', 'auth: {0}', 'disk: {0}']) expect(sync).toContain(`#[error(${JSON.stringify(head)})]`);
    expect(sync).toContain('#[error("quota: the pool {pool} is full ({used} of {limit} bytes)")]');
    const host = readFileSync(new URL('../../../../crates/sync-host/src/switch.rs', import.meta.url), 'utf8');
    expect(host).toContain('pub const STEP_NO_ACCOUNT: &str = "no_account";');
  });

  it('says every answer of the storage in words', () => {
    const cases: [string, string][] = [
      ['auth: get: 403 Forbidden no_account: the signer has no account of Veydan Cloud (request a0390133497e899c)', 'settings_sync_err_no_account'],
      ['storage: put: 403 Forbidden read_only: the plan ran out: reading and deleting only until=1767225600 (request r1)', 'settings_sync_err_read_only'],
      ['quota: the pool files is full (10 of 10 bytes)', 'settings_sync_err_full'],
      ['auth: locked: the lock is closed', 'settings_sync_err_locked'],
      ['auth: get: 403 Forbidden suspended: the account is suspended (request r1)', 'settings_sync_err_denied'],
      ['auth: get: 401 Unauthorized expired: the event is too old (request r1)', 'settings_sync_err_denied'],
      ['auth: webdav get: 401 Unauthorized ', 'settings_sync_err_denied'],
      ['storage: get: no host of Veydan Cloud answered (https://eu-1.example): error sending request (os error 101)', 'settings_sync_err_unreachable'],
      [ERR_VAULT_MISMATCH, 'settings_sync_no_vault'],
      [ERR_NO_VAULT, 'settings_sync_no_vault'],
      [`storage: ${ERR_NO_ATOMIC_MOVE}`, 'settings_sync_storage_no_move'],
      [`${ERR_VAULT_UNREAD}: a log is missing`, 'settings_sync_join_unread'],
      ['auth: messenger_stopped: the messenger has not started yet', 'settings_sync_err_other'],
      ['disk: storage: the box is not writable', 'settings_sync_err_other'],
      ['integrity: a broken file', 'settings_sync_err_other'],
      ['sync is not ready: the checks of the data file at the start did not pass', 'settings_sync_err_other'],
    ];
    for (const [message, key] of cases) expect(lastErrorKey(message), message).toBe(key);
  });

  // The coordinator of 2026-12-10: a change of account that waits has words of its own, never «did not finish».
  it('says a change of account that waits in its own words', () => {
    const host = readFileSync(new URL('../../../../crates/sync-host/src/switch.rs', import.meta.url), 'utf8');
    expect(host).toContain(`pub const WORD_SWITCH_WAITS: &str = "${SWITCH_WAITS}";`);
    expect(host).toContain('pub const WAITS_IN_USE: &str = "in_use";');
    expect(host).toContain(`pub const WAITS_LOCKED: &str = "${SWITCH_WAITS_LOCKED.slice(SWITCH_WAITS.length + 2)}";`);
    const inUse = `${SWITCH_WAITS}: in_use: 2 items of the account before are in use on this device (a browser profile that runs) and go when they are free; until then nothing is sent and no vault is joined`;
    const locked = `${SWITCH_WAITS}: locked: the lock of the account before is closed; it goes, and what is under its key moves, once the app is unlocked; until then nothing is sent and no vault is joined`;
    expect(lastErrorKey(inUse)).toBe('settings_sync_switch_waits');
    expect(lastErrorKey(locked)).toBe('settings_sync_err_locked');
    expect(lastErrorKey(inUse)).not.toBe('settings_sync_err_other');
    expect(switchWaitsKey('storage: get: connection refused')).toBeNull();
    expect(switchWaitsKey(null)).toBeNull();
  });

  it('reads a storage answer of a command too, and nothing else', () => {
    expect(storageAnswerKey({ code: 'other', message: 'auth: get: 403 Forbidden no_account' })).toBe('settings_sync_err_no_account');
    expect(storageAnswerKey({ code: 'other', message: 'sync folder is not set' })).toBeNull();
    expect(storageAnswerKey(null)).toBeNull();
    expect(storageAnswerKey('')).toBeNull();
  });

  it('tells a vault gone from the storage: none there, or another', () => {
    expect(isVaultGone(ERR_VAULT_MISMATCH)).toBe(true);
    expect(isVaultGone(`storage: ${ERR_NO_VAULT}`)).toBe(true);
    expect(isVaultGone('storage: offline')).toBe(false);
    expect(isVaultGone(null)).toBe(false);
  });
});
