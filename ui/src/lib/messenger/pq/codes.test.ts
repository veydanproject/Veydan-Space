// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { messengerApi } from '../api';
import { messengerTranslations } from '../i18n';
import { PQ_CODES, PQ_NETWORK, pqCode, pqFlowRefusal, pqKey, pqRefusal, pqResetRefusal, pqWaits, silentRelays } from './codes';

describe('the words of the post-quantum protection', () => {
  it('are found in the text of an error, in its code, and in the text of a channel', () => {
    expect(pqCode({ code: 'other', message: 'pq_peer_key_unknown' })).toBe('pq_peer_key_unknown');
    expect(pqCode('pq_own_key_unknown')).toBe('pq_own_key_unknown');
    // A module Cloud error carries the word as its code.
    expect(pqCode({ code: 'escrow_other_account', message: 'a sentence of the host' })).toBe('escrow_other_account');
    // The channels say `<word>: <word>`.
    expect(pqCode({ code: 'other', message: 'pq_peer_key_unknown: pq_peer_key_unknown' })).toBe('pq_peer_key_unknown');
    expect(pqCode(new Error('the relay is away'))).toBeNull();
    // A word inside another word is no word.
    expect(pqCode('xpq_off_ish')).toBeNull();
  });

  it('every word has one sentence in English and in Russian, and none is the word itself', () => {
    for (const code of PQ_CODES) {
      const en = (messengerTranslations.en as Record<string, string>)[pqKey(code)];
      const ru = (messengerTranslations.ru as Record<string, string>)[pqKey(code)];
      expect(en, code).toBeTruthy();
      expect(ru, code).toBeTruthy();
      expect(en).not.toContain(code);
      expect(ru).not.toContain(code);
    }
  });

  it('only the two that a word of the relays lifts wait', () => {
    expect(pqWaits('pq_peer_key_unknown')).toBe(true);
    expect(pqWaits({ code: 'other', message: 'pq_own_key_unknown' })).toBe(true);
    expect(pqWaits('pq_needs_confirm')).toBe(false);
    expect(pqWaits('dm_blocked')).toBe(false);
  });

  it('are worded through the translator, null when the error is not one', () => {
    expect(pqRefusal('pq_unreadable', (k) => `[${k}]`)).toBe('[msg_pq_err_pq_unreadable]');
    expect(pqRefusal('dm_blocked', (k) => k)).toBeNull();
  });

  it('has the words of the account and of the group key, and none of the device link', () => {
    for (const word of ['pq_exists', 'pq_relay_silent', 'pq_unsettled', 'group_key_wrap_classical']) expect(PQ_CODES).toContain(word);
    expect(PQ_CODES.some((c) => c.startsWith('link_'))).toBe(false);
  });
});

describe('the sentence of anything that went wrong in the flows of the protection', () => {
  const tr = (k: string) => `[${k}]`;
  it('is the word of the protection, the escrow or the backup, by its code or its text', () => {
    expect(pqFlowRefusal({ code: 'bad_words', message: 'bad words' }, tr)).toBe('[msg_pq_words_bad]');
    expect(pqFlowRefusal({ code: 'not_found', message: 'x' }, tr)).toBe('[msg_pq_words_not_found]');
    expect(pqFlowRefusal({ code: 'escrow_invalid', message: 'x' }, tr)).toBe('[msg_pq_words_invalid]');
    expect(pqFlowRefusal({ code: 'escrow_no_secret', message: 'x' }, tr)).toBe('[msg_pq_err_escrow_no_secret]');
    expect(pqFlowRefusal('pq_generation_stale', tr)).toBe('[msg_pq_err_pq_generation_stale]');
    // A key backup not opened: the codes of the identity (`messenger_identity::error_code`), as `other` answers them.
    expect(pqFlowRefusal({ code: 'other', message: 'backup_wrong_password' }, tr)).toBe('[msg_pq_err_wrong_backup]');
    expect(pqFlowRefusal({ code: 'other', message: 'backup_not_backup' }, tr)).toBe('[msg_pq_err_not_backup]');
    expect(pqFlowRefusal({ code: 'identity_other_account', message: 'x' }, tr)).toBe('[msg_pq_err_pq_backup_other_account]');
  });

  it('never matches the English of Rust: a text that only looks like a backup refusal is the generic sentence', () => {
    for (const message of ['crypto error: wrong password or corrupted backup', 'invalid input: backup must start with ncryptsec1 or vbackup1', 'not a valid vbackup']) {
      expect(pqFlowRefusal({ code: 'other', message }, tr)).toBe('[msg_pq_err_generic]');
    }
    // A word inside a longer text is not the word.
    expect(pqFlowRefusal({ code: 'other', message: 'backup_wrong_password: x' }, tr)).toBe('[msg_pq_err_generic]');
  });

  it('words the way to Veydan Cloud failing with its own sentence, which offers to try again (task 22 of 2026-12-12)', () => {
    // What `cloud_recovery_take_secret` answers when the escrow is not reached (crates/cloud/src/escrow.rs, api.rs).
    expect(pqFlowRefusal({ code: 'transport', message: 'error sending request', request_id: null }, tr)).toBe('[msg_pq_err_offline]');
    expect(pqFlowRefusal({ code: 'no_host', message: 'no host of the vault of Veydan Cloud is known on this device' }, tr)).toBe('[msg_pq_err_no_host]');
    expect(pqFlowRefusal({ code: 'internal', message: 'the server answered 502' }, tr)).toBe('[msg_pq_err_no_host]');
    expect(pqFlowRefusal({ code: 'rate_limited', message: 'the server answered 429' }, tr)).toBe('[msg_pq_err_rate_limited]');
    expect(pqFlowRefusal({ code: 'auth_expired', message: "the clock of this device differs from the server's by 900 s" }, tr)).toBe('[msg_pq_err_clock]');
    // By the code alone: the same word as the text of an error of the messenger is no failure of the way.
    expect(pqFlowRefusal({ code: 'other', message: 'transport' }, tr)).toBe('[msg_pq_err_generic]');
    expect(pqFlowRefusal({ code: 'toString', message: 'x' }, tr)).toBe('[msg_pq_err_generic]');
    // Every sentence is in English and in Russian, offers to try again, and is not the generic one.
    const en = messengerTranslations.en as Record<string, string>;
    const ru = messengerTranslations.ru as Record<string, string>;
    for (const key of Object.values(PQ_NETWORK)) {
      expect(en[key], key).toMatch(/try again/i);
      expect(ru[key], key).toMatch(/попробуйте/i);
      expect(en[key]).not.toBe(en.msg_pq_err_generic);
    }
  });

  it('is a generic sentence for the rest: never the raw text of the error', () => {
    for (const e of [{ code: 'messenger_stopped', message: 'messenger stopped' }, { code: 'other', message: 'unknown command cloud_status' }, new Error('boom'), 'nothing', undefined, []]) {
      expect(pqFlowRefusal(e, tr)).toBe('[msg_pq_err_generic]');
    }
  });
});

describe('whether the account has Veydan Cloud', () => {
  const preview = (p: object) => { (globalThis as { __pq?: object }).__pq = p; };
  it('counts an account kept on this device while its server is away, and takes no Cloud for a product without it', async () => {
    preview({ cloud: true });
    expect(await messengerApi.pq.hasCloud()).toBe(true);
    // The server is away: the account is only kept here, and the person is a Cloud user all the same.
    preview({ cloud: false, cloudKept: true });
    expect(await messengerApi.pq.hasCloud()).toBe(true);
    preview({});
    expect(await messengerApi.pq.hasCloud()).toBe(false);
    // The command is not there (a product without Cloud): no Cloud.
    preview({ cloudDown: true });
    expect(await messengerApi.pq.hasCloud()).toBe(false);
    preview({});
  });

  it('words a refusal of the reset by the store as the earlier PIN, and the rest as the flows do', () => {
    const tr = (k: string) => `[${k}]`;
    // `messenger_pq_reset` while a replaced key of the vault waits for the earlier PIN.
    expect(pqResetRefusal({ code: 'other', message: 'pq_reset_store_pin' }, tr)).toBe('[msg_pq_reset_pin]');
    // Any other failure of the store is no earlier PIN.
    expect(pqResetRefusal({ code: 'db', message: 'disk I/O error' }, tr)).toBe('[msg_pq_err_generic]');
    expect(pqResetRefusal({ code: 'db', message: 'the value may be under a replaced key of the vault that is still closed (1 waiting)' }, tr)).toBe('[msg_pq_err_generic]');
    expect(pqResetRefusal({ code: 'secrets_unread' }, tr)).toBe('[msg_pq_err_generic]');
    expect(pqResetRefusal({ code: 'other', message: 'pq_reset_unconfirmed: x' }, tr)).toBe('[msg_pq_err_pq_reset_unconfirmed]');
    expect(pqResetRefusal(new Error('boom'), tr)).toBe('[msg_pq_err_generic]');
  });

  it('words the preview refusal of the reset as the command answers it', async () => {
    const tr = (k: string) => `[${k}]`;
    (globalThis as { __pq?: object }).__pq = { resetError: 'pq_reset_store_pin' };
    const refused = await messengerApi.pq.reset().then(() => null, (e: unknown) => e);
    expect(refused).toEqual({ code: 'other', message: 'pq_reset_store_pin' });
    expect(pqResetRefusal(refused, tr)).toBe('[msg_pq_reset_pin]');
    (globalThis as { __pq?: object }).__pq = {};
  });

  it('names the silent servers when the refusal names them, without the address of their key', () => {
    const e = { code: 'other', message: 'pq_relay_silent: the home relays wss://node-1.example.net, wss://r2.example.org/ did not answer about the key record of this account' };
    expect(silentRelays(e)).toEqual(['node-1.example.net', 'r2.example.org']);
    expect(pqRefusal(e, (k, p) => `[${k}${p ? ':' + p.names : ''}]`)).toBe('[msg_pq_err_pq_relay_silent_named:node-1.example.net, r2.example.org]');
    // No names in the text: the sentence that names none.
    expect(pqRefusal('pq_relay_silent', (k, p) => `[${k}${p ? ':' + p.names : ''}]`)).toBe('[msg_pq_err_pq_relay_silent]');
    expect(silentRelays('pq_relay_silent')).toEqual([]);
    // The 12 words issued before the servers confirmed the key: a sentence, never the code.
    expect(pqFlowRefusal({ code: 'pq_unsettled', message: 'pq_unsettled' }, (k) => `[${k}]`)).toBe('[msg_pq_err_pq_unsettled]');
  });
});
