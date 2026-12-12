// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { mockCommand } from '$lib/core/api';
import { IDLE_REQUEST, NO_TRUSTEES, type CloudHelpView, type CloudRecoveryKeyStatus, type CloudRequestView, type CloudTrustees } from '$lib/cloud/api';
import { forcesReissue, needsReissueFirst } from '$lib/cloud/accessWords';
import { stepWay } from '$lib/cloud/vaultWords';
import {
  AlertsStore,
  daysBetween,
  foldAlerts,
  healthKey,
  helpInputOf,
  HelpStore,
  forgetLockRequest,
  lockRequestRunning,
  needUpdateNames,
  pickMark,
  RecoverStore,
  runsForLock,
  sharesSent,
  showsDelivery,
  shortKey,
  socialErrorKey,
  trusteeMark,
  trusteesLine,
  TrusteesStore,
} from '$lib/cloud/social.svelte';

const OWNER = '3f'.repeat(32);
const people = [
  { pubkey: '11'.repeat(32), name: 'Ann' },
  { pubkey: '22'.repeat(32), name: 'Ben' },
  { pubkey: '33'.repeat(32), name: 'Cid' },
  { pubkey: '44'.repeat(32), name: 'Dan' },
];
const configured: CloudTrustees = {
  configured: true, k: 2, n: 3, generation: 1,
  people: people.slice(0, 3).map((p, i) => ({ ...p, index: i + 1, health: i === 2 ? 'waiting' : 'alive', acked_at: 1, checked_at: i === 2 ? null : 1_791_000_000, owed: false })),
  acked: 2, alive: 2, checked_at: 1_791_000_000, stale: false,
};

function refuse(code: string) {
  return () => {
    throw { code, message: code, request_id: null };
  };
}

describe('the words of the screens', () => {
  it('name the health, the days and the errors', () => {
    expect(healthKey('not_delivered')).toBe('cloud_trustee_not_delivered');
    expect(daysBetween(1_791_000_000, 1_791_000_000 + 12 * 86_400 + 5)).toBe(12);
    expect(daysBetween(5, 1)).toBe(0);
    expect(socialErrorKey({ code: 'code_mismatch', message: '', request_id: null })).toBe('cloud_help_err_code_mismatch');
    expect(socialErrorKey({ code: 'frozen', message: '', request_id: null })).toBe('cloud_recover_err_frozen');
    expect(socialErrorKey({ code: 'something_else', message: '', request_id: null })).toBeNull();
    expect(socialErrorKey(null)).toBeNull();
    expect(shortKey(`npub1${'x'.repeat(58)}`)).toBe(`npub1xxxxxxx…xxxx`);
    expect(shortKey('short')).toBe('short');
    expect(trusteesLine(configured, { of: (k, n) => `${k} of ${n}`, alive: (a, n) => `alive ${a}/${n}` })).toBe('2 of 3 · alive 2/3');
    expect(trusteesLine(NO_TRUSTEES, { of: () => 'x', alive: () => 'y' })).toBe('');
    expect(sharesSent(configured)).toBe(true);
    expect(sharesSent({ ...configured, people: configured.people.map((p, i) => ({ ...p, owed: i === 1 })) })).toBe(false);
    expect(sharesSent(NO_TRUSTEES)).toBe(false);
    // Round 9, 2a: a stale set says nothing of how its shares went.
    const stale = { ...configured, stale: true };
    expect(sharesSent(stale)).toBe(false);
    expect(showsDelivery(configured)).toBe(true);
    expect(showsDelivery(stale)).toBe(false);
    expect(trusteeMark(stale, stale.people[0])).toBeNull();
    expect(trusteeMark(configured, { ...configured.people[0], health: 'not_delivered' })).toEqual({ tone: 'bad', key: 'cloud_trustee_not_delivered' });
    expect(trusteeMark(configured, { ...configured.people[0], health: 'alive' })).toEqual({ tone: 'ok', key: 'cloud_trustee_alive' });
    expect(trusteesLine(stale, { of: (k, n) => `${k} of ${n}`, alive: (a, n) => `alive ${a}/${n}` })).toBe('2 of 3');
  });

  it('read the link of a card into the input of the help', () => {
    expect(helpInputOf(`?npub=${OWNER}&code=AB7K-2QZD-9MXP`)).toBe(`veydan://recover/${OWNER}?c=AB7K-2QZD-9MXP`);
    expect(helpInputOf(`?npub=${OWNER}`)).toBe(OWNER);
    expect(helpInputOf('?code=AB7K')).toBe('');
    expect(helpInputOf('')).toBe('');
  });
});

describe('the trusted people', () => {
  it('picks 3 to 7 people with k within them and sends the shares', async () => {
    let sent: Record<string, unknown> | null = null;
    mockCommand('cloud_trustees_status', NO_TRUSTEES);
    mockCommand('cloud_contacts_approved', people);
    mockCommand('cloud_trustees_setup', (args: Record<string, unknown>) => {
      sent = args;
      return configured;
    });
    const store = new TrusteesStore();
    await store.load();
    store.startFromStatus();
    expect(store.chosen).toEqual([]);
    expect(store.k).toBe(3);
    expect(store.ready).toBe(false);
    for (const p of people.slice(0, 2)) store.toggle(p.pubkey);
    expect(store.k).toBe(2);
    expect(store.ready).toBe(false);
    store.toggle(people[2].pubkey);
    expect(store.ready).toBe(true);
    store.k = 2;
    expect(await store.save()).toBe(true);
    expect(sent).toEqual({ k: 2, people: people.slice(0, 3) });
    expect(store.status.configured).toBe(true);
    // Unticking shrinks k when it was above the count.
    store.k = 3;
    store.toggle(people[2].pubkey);
    expect(store.k).toBe(2);
    // «Заменить» starts the picker without that person.
    store.replace(people[1].pubkey);
    expect(store.chosen).toEqual([people[0].pubkey, people[2].pubkey]);
    expect(store.k).toBe(2);
  });

  it('keeps the error of a refusal and turns the set off', async () => {
    mockCommand('cloud_trustees_status', configured);
    mockCommand('cloud_contacts_approved', people);
    mockCommand('cloud_trustees_setup', refuse('rk_not_issued'));
    const store = new TrusteesStore();
    await store.load();
    store.startFromStatus();
    expect(store.chosen).toHaveLength(3);
    expect(await store.save()).toBe(false);
    expect(socialErrorKey(store.error)).toBe('cloud_social_err_rk_not_issued');
    mockCommand('cloud_trustees_disable', 3);
    mockCommand('cloud_trustees_status', NO_TRUSTEES);
    expect(await store.disable()).toBe(true);
    expect(store.status.configured).toBe(false);
    mockCommand('cloud_trustees_check', configured);
    await store.check();
    expect(store.status.alive).toBe(2);
  });
});

describe('someone whose app is before the protection (variant A, 2026-12-12)', () => {
  const cid = people[2].pubkey;
  /** The asks the store started on its own have answered. */
  const settled = () => new Promise((done) => setTimeout(done, 0));

  it('is named in the order of the picker, by name or by key, and marked on their row', () => {
    expect(needUpdateNames(people, [people[3].pubkey, cid])).toEqual(['Cid', 'Dan']);
    expect(needUpdateNames([{ pubkey: '55'.repeat(32), name: ' ' }], ['55'.repeat(32)])).toEqual([shortKey('55'.repeat(32))]);
    expect(needUpdateNames(people, [])).toEqual([]);
    expect(pickMark([cid], cid)).toBe('cloud_trustee_needs_update');
    expect(pickMark([cid], people[0].pubkey)).toBeNull();
    expect(socialErrorKey({ code: 'trustee_needs_update', message: '', request_id: null })).toBe('cloud_social_err_trustee_needs_update');
  });

  it('is asked when chosen and taken out of the chosen; chosen again, asked again', async () => {
    let named: string[] = [cid];
    const asked: unknown[] = [];
    mockCommand('cloud_trustees_status', NO_TRUSTEES);
    mockCommand('cloud_contacts_approved', people);
    mockCommand('cloud_trustees_need_update', (args: { people: string[] }) => {
      asked.push(args.people);
      return args.people.filter((p) => named.includes(p));
    });
    const store = new TrusteesStore();
    await store.load();
    store.startFromStatus();
    for (const p of people.slice(0, 3)) store.toggle(p.pubkey);
    await settled();
    expect(asked).toEqual([[people[0].pubkey], [people[1].pubkey], [cid]]);
    expect(store.chosen).toEqual([people[0].pubkey, people[1].pubkey]);
    expect(store.needUpdate).toEqual([cid]);
    expect(store.ready).toBe(false);
    // Cid updated: chosen again, he stays.
    named = [];
    store.toggle(cid);
    await store.askUpdate([cid]);
    expect(store.chosen).toEqual(people.slice(0, 3).map((p) => p.pubkey));
    expect(store.needUpdate).toEqual([]);
  });

  it('a key not known yet is not named', async () => {
    mockCommand('cloud_contacts_approved', people);
    mockCommand('cloud_trustees_need_update', refuse('no_relay'));
    const store = new TrusteesStore();
    await store.load();
    store.chosen = [cid];
    await store.askUpdate([cid]);
    expect(store.chosen).toEqual([cid]);
    expect(store.needUpdate).toEqual([]);
  });

  it('a refused setup names who, and leads to no new seed phrase', async () => {
    mockCommand('cloud_trustees_status', configured);
    mockCommand('cloud_contacts_approved', people);
    mockCommand('cloud_trustees_need_update', (args: { people: string[] }) => args.people.filter((p) => p === cid));
    mockCommand('cloud_trustees_setup', refuse('trustee_needs_update'));
    const store = new TrusteesStore();
    await store.load();
    // A set in place with Cid in it (dealt before the protection): the picker asks of it at once.
    store.startFromStatus();
    await settled();
    expect(store.chosen).toEqual([people[0].pubkey, people[1].pubkey]);
    expect(needUpdateNames(store.approved, store.needUpdate)).toEqual(['Cid']);
    // The setup itself refuses (a picker that did not ask): named, no error left, no new words.
    store.chosen = people.slice(0, 3).map((p) => p.pubkey);
    store.needUpdate = [];
    expect(await store.save()).toBe(false);
    expect(store.needUpdate).toEqual([cid]);
    expect(store.chosen).toEqual([people[0].pubkey, people[1].pubkey]);
    expect(store.error).toBeNull();
    expect(needsReissueFirst(null, { code: 'trustee_needs_update', message: '', request_id: null })).toBe(false);
    // Nobody named after the refusal (the answer did not come): the sentence of the code says it.
    mockCommand('cloud_trustees_need_update', refuse('no_relay'));
    store.chosen = people.slice(0, 3).map((p) => p.pubkey);
    store.needUpdate = [];
    expect(await store.save()).toBe(false);
    expect(socialErrorKey(store.error)).toBe('cloud_social_err_trustee_needs_update');
  });

  it('step 4 opens the picker: words that carried the secret alone ask for no new ones', () => {
    expect(stepWay(4)).toBe('trustees');
    // Rust no longer says `shares_need_reissue` for words that only carried the secret (escrow::needs_reissue).
    const words = { shares_need_reissue: false } as CloudRecoveryKeyStatus;
    expect(forcesReissue(words, false)).toBe(false);
    expect(needsReissueFirst(words, null)).toBe(false);
  });
});

describe('the help to a friend', () => {
  const open: CloudHelpView = {
    npub: OWNER, name: 'Owner', request_id: '9c', code: 'AB7K-2QZD-9MXP', state: 'open',
    created_at: 1, expires_at: 1801, closed_at: null, generation: 1, code_matches: true, can_confirm: true,
  };

  it('looks the request up and confirms only with the checkbox', async () => {
    mockCommand('cloud_help_lookup', open);
    mockCommand('cloud_help_confirm', { request_id: '9c', expires_at: 1801 });
    const store = new HelpStore();
    await store.lookup('');
    expect(store.error?.code).toBe('bad_npub');
    await store.lookup(`veydan://recover/${OWNER}?c=AB7K-2QZD-9MXP`);
    expect(store.phase).toBe('shown');
    expect(store.view?.code).toBe('AB7K-2QZD-9MXP');
    await store.confirmRequest();
    expect(store.phase).toBe('shown');
    expect(store.error?.code).toBe('confirm_required');
    store.spoke = true;
    await store.confirmRequest();
    expect(store.phase).toBe('sent');
  });

  it('shows a tampered or cancelled request without a button', async () => {
    mockCommand('cloud_help_lookup', { ...open, code_matches: false, can_confirm: false });
    const store = new HelpStore();
    await store.lookup(OWNER);
    store.spoke = true;
    await store.confirmRequest();
    expect(store.error?.code).toBe('confirm_required');
    expect(store.phase).toBe('shown');
    mockCommand('cloud_help_lookup', { ...open, state: 'cancelled', closed_at: 900, can_confirm: false });
    await store.lookup(OWNER);
    expect(store.view?.state).toBe('cancelled');
    mockCommand('cloud_help_close', undefined);
    await store.close();
    expect(store.phase).toBe('closed');
    expect(store.view).toBeNull();
    mockCommand('cloud_help_lookup', refuse('no_share'));
    store.reset();
    await store.lookup(OWNER);
    expect(socialErrorKey(store.error)).toBe('cloud_help_err_no_share');
    expect(store.phase).toBe('input');
  });
});

describe('the request of a clean install', () => {
  const waiting: CloudRequestView = {
    ...IDLE_REQUEST, phase: 'waiting', npub: OWNER, request_id: '9c', code: 'AB7K-2QZD-9MXP',
    link: `veydan://recover/${OWNER}?c=AB7K-2QZD-9MXP`, k: 2, n: 3, created_at: 1, expires_at: 1801,
  };

  it('starts, counts the confirmations and finishes with the words', async () => {
    mockCommand('cloud_recover_start', waiting);
    const store = new RecoverStore();
    await store.start('');
    expect(store.error?.code).toBe('bad_npub');
    await store.start(OWNER);
    expect(store.view.phase).toBe('waiting');
    mockCommand('cloud_recover_poll', { ...waiting, confirmed: [{ npub: people[0].pubkey, index: 1, forged: false }] });
    await store.poll();
    expect(store.view.confirmed).toHaveLength(1);
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected', confirmed: [{ npub: people[0].pubkey, index: 1, forged: false }, { npub: people[1].pubkey, index: 2, forged: true }] });
    await store.poll();
    expect(store.view.phase).toBe('collected');
    // The key together is still followed: a poll that fails changes nothing…
    mockCommand('cloud_recover_poll', refuse('never'));
    await store.poll();
    expect(store.view.phase).toBe('collected');
    // …and a key found not to be the account's sends the request back to waiting.
    mockCommand('cloud_recover_poll', { ...waiting, tried: 1 });
    await store.poll();
    expect(store.view).toMatchObject({ phase: 'waiting', tried: 1 });
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected', tried: 1 });
    await store.poll();
    expect(store.view.phase).toBe('collected');
    mockCommand('cloud_recover_finish', {
      restored: { npub: OWNER, lock: 'kept', k: 2, n: 3, generation: 1, escrow_refreshed: null },
      words: 'a b c d e f g h i j k l', closed: true,
    });
    mockCommand('cloud_recover_peek', { lock: true });
    expect(await store.peek()).toBe(true);
    expect(await store.finish({ password: '4821', kind: 'pin', hint: null, old: false })).toBe(true);
    expect(store.recovered?.words.split(' ')).toHaveLength(12);
    expect(store.view.phase).toBe('restored');
  });

  it('follows the request after a look or a restore that found no key', async () => {
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected' });
    const store = new RecoverStore();
    await store.load(false);
    expect(store.view.phase).toBe('collected');
    // The look dropped the only key: the screen goes back to waiting.
    mockCommand('cloud_recover_peek', refuse('not_found'));
    mockCommand('cloud_recover_poll', { ...waiting, tried: 1 });
    expect(await store.peek()).toBeNull();
    expect(store.view).toMatchObject({ phase: 'waiting', tried: 1 });
    // The same after a restore.
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected', tried: 1 });
    await store.poll();
    mockCommand('cloud_recover_finish', refuse('other_account'));
    mockCommand('cloud_recover_poll', { ...waiting, tried: 2 });
    expect(await store.finish({ password: '4821', kind: 'pin', hint: null, old: false })).toBe(false);
    expect(store.view).toMatchObject({ phase: 'waiting', tried: 2 });
    expect(store.error?.code).toBe('other_account');
  });

  it('looks again while the look drops keys and clears the error of the last look', async () => {
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected' });
    const store = new RecoverStore();
    await store.load(false);
    // The first look drops a key and stops; another key is together.
    let peeks = 0;
    mockCommand('cloud_recover_peek', () => {
      peeks += 1;
      if (peeks === 1) throw { code: 'not_found', message: 'not_found', request_id: null };
      return { lock: true };
    });
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected', tried: 1 });
    expect(await store.look()).toEqual({ lock: true, tried: 1 });
    expect(peeks).toBe(2);
    expect(store.error).toBeNull();
    // A look that fails and drops nothing is not repeated.
    mockCommand('cloud_recover_peek', () => {
      peeks += 1;
      throw { code: 'storage', message: 'storage', request_id: null };
    });
    expect(await store.look()).toEqual({ lock: null, tried: 1 });
    expect(peeks).toBe(3);
    expect(store.error?.code).toBe('storage');
  });

  it('takes a look the request did not make for no error', async () => {
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected' });
    const store = new RecoverStore();
    await store.load(false);
    // The keys together are not of the set of the owner, or enough were
    // looked at: the secret is asked and the restore tries them.
    mockCommand('cloud_recover_peek', refuse('not_collected'));
    expect(await store.look()).toEqual({ lock: null, tried: 0 });
    expect(store.error).toBeNull();
  });

  it('keeps the refusal of the server and cancels', async () => {
    mockCommand('cloud_recover_start', refuse('frozen'));
    const store = new RecoverStore();
    await store.start(OWNER);
    expect(store.view.phase).toBe('failed');
    expect(socialErrorKey(store.error)).toBe('cloud_recover_err_frozen');
    mockCommand('cloud_recover_cancel', undefined);
    await store.cancel();
    expect(store.view).toEqual(IDLE_REQUEST);
    expect(store.error).toBeNull();
  });
});

describe('the request from the locked screen', () => {
  const waiting: CloudRequestView = {
    ...IDLE_REQUEST, phase: 'waiting', npub: OWNER, request_id: '9d', code: 'AB7K-2QZD-9MXP',
    link: `veydan://recover/${OWNER}?c=AB7K-2QZD-9MXP`, k: 2, n: 3, created_at: 1, expires_at: 1801, for_lock: true,
  };

  it('names a key of another account and a key that does not open the lock', () => {
    expect(socialErrorKey({ code: 'not_this_account', message: '', request_id: null })).toBe('cloud_recover_err_not_this_account');
    expect(socialErrorKey({ code: 'not_this_lock', message: '', request_id: null })).toBe('cloud_recover_err_not_this_lock');
  });

  it('starts for the lock, reopens on a running request and opens the lock with the words', async () => {
    let asked: unknown = null;
    mockCommand('cloud_recover_start', (args: unknown) => {
      asked = args;
      return waiting;
    });
    const store = new RecoverStore();
    await store.start(OWNER, true);
    expect(asked).toEqual({ npub: OWNER, lock: true });
    expect(store.view.for_lock).toBe(true);

    // The locked screen asks the backend: a request for the lock runs, one of a clean install does not count.
    mockCommand('cloud_recover_poll', waiting);
    expect(await lockRequestRunning()).toBe(true);
    expect(runsForLock({ ...waiting, phase: 'collected' })).toBe(true);
    expect(runsForLock({ ...waiting, phase: 'expired' })).toBe(false);
    expect(runsForLock({ ...waiting, for_lock: false })).toBe(false);
    const again = new RecoverStore();
    await again.load(true);
    expect(again.view.phase).toBe('waiting');
    mockCommand('cloud_recover_poll', { ...waiting, for_lock: false });
    expect(await lockRequestRunning()).toBe(false);
    await again.load(true);
    expect(again.view).toEqual(IDLE_REQUEST);

    // A refusal of the lock keeps the key together; the screen reads the request again.
    mockCommand('cloud_recover_unlock', refuse('not_this_lock'));
    mockCommand('cloud_recover_poll', { ...waiting, phase: 'collected' });
    expect(await store.unlock({ password: '4821', kind: 'pin', hint: null })).toBeNull();
    expect(socialErrorKey(store.error)).toBe('cloud_recover_err_not_this_lock');
    expect(store.view.phase).toBe('collected');
    mockCommand('cloud_recover_unlock', { words: 'a b c d e f g h i j k l', closed: true });
    expect(await store.unlock({ password: '4821', kind: 'pin', hint: null })).toEqual({ words: 'a b c d e f g h i j k l', closed: true });
    expect(store.view).toEqual(IDLE_REQUEST);
  });

  it('is let go when the lock opened another way, and only a request for the lock', async () => {
    let cancelled = 0;
    mockCommand('cloud_recover_cancel', () => {
      cancelled++;
    });
    mockCommand('cloud_recover_poll', { ...waiting, for_lock: false });
    await forgetLockRequest();
    expect(cancelled).toBe(0);
    mockCommand('cloud_recover_poll', IDLE_REQUEST);
    await forgetLockRequest();
    expect(cancelled).toBe(0);
    mockCommand('cloud_recover_poll', waiting);
    await forgetLockRequest();
    expect(cancelled).toBe(1);
  });
});

describe('the alerts of the owner', () => {
  it('loads the alerts, cancels a request and dismisses the rest', async () => {
    const requested = { id: 'c1', t: 'recovery.requested', request_id: '9c', created_at: 1, expires_at: 1801, at: 1 };
    const read = { id: 'c2', t: 'recovery.escrow_read', request_id: null, created_at: null, expires_at: null, at: 2 };
    mockCommand('cloud_recovery_alerts', [requested, read]);
    let cancelledId = '';
    mockCommand('cloud_recovery_cancel', (args: Record<string, unknown>) => {
      cancelledId = String(args.requestId);
      return { state: 'cancelled', frozen_until: 1_791_604_800 };
    });
    let dismissed = '';
    mockCommand('cloud_recovery_alert_dismiss', (args: Record<string, unknown>) => {
      dismissed = String(args.id);
    });
    const store = new AlertsStore();
    await store.load();
    expect(store.alerts).toHaveLength(2);
    expect(await store.cancel('9c')).toBe(true);
    expect(cancelledId).toBe('9c');
    expect(store.cancelled?.frozen_until).toBe(1_791_604_800);
    expect(store.alerts.map((a) => a.id)).toEqual(['c2']);
    await store.dismiss('c2');
    expect(dismissed).toBe('c2');
    expect(store.alerts).toEqual([]);
    mockCommand('cloud_recovery_cancel', refuse('request_closed'));
    expect(await store.cancel('9d')).toBe(false);
    expect(store.error?.code).toBe('request_closed');
  });

  it('remembers which requests are over, for the card in the chat with the bot', async () => {
    const alertOf = (id: string, request: string | null) => ({ id, t: request ? 'recovery.requested' : 'recovery.restored', request_id: request, created_at: 1, expires_at: 1801, at: 1 });
    mockCommand('cloud_recovery_alerts', [alertOf('c1', 'r1'), alertOf('c2', 'r2'), alertOf('c3', 'r3'), alertOf('c4', null)]);
    mockCommand('cloud_recovery_alert_dismiss', undefined);
    const store = new AlertsStore();
    await store.load();
    expect(store.closed).toEqual({});

    // Cancelled here: the answer, with the freeze.
    mockCommand('cloud_recovery_cancel', { state: 'cancelled', frozen_until: 1_791_604_800 });
    await store.cancel('r1');
    expect(store.closed.r1).toEqual({ state: 'cancelled', frozen_until: 1_791_604_800 });

    // Closed by hand: the request is as open as it was.
    await store.dismiss('c2');
    store.take([alertOf('c3', 'r3'), alertOf('c4', null)]);
    expect(store.closed.r2).toBeUndefined();

    // Its alert went without a hand of this device: another device cancelled it.
    store.take([alertOf('c4', null)]);
    expect(store.closed.r3).toEqual({ state: 'cancelled', frozen_until: null });
    expect(store.closed.r1?.frozen_until).toBe(1_791_604_800);

    // Refused as over: nothing is left to cancel. Any other refusal leaves the button.
    mockCommand('cloud_recovery_cancel', refuse('request_closed'));
    await store.cancel('r5');
    expect(store.closed.r5).toEqual({ state: 'closed', frozen_until: null });
    mockCommand('cloud_recovery_cancel', refuse('rate_limited'));
    await store.cancel('r6');
    expect(store.closed.r6).toBeUndefined();
  });
});

describe('the banners of the alerts (QA 2026-12-10)', () => {
  const read = (id: string, at: number, own?: boolean) => ({ id, t: 'recovery.escrow_read', request_id: null, created_at: null, expires_at: null, at, own });
  const requested = (id: string, request: string, at: number) => ({ id, t: 'recovery.requested', request_id: request, created_at: at, expires_at: at + 1800, at });

  it('folds the same notice into one banner, the newest, and keeps every request apart (D9)', () => {
    const folded = foldAlerts([read('c1', 1), requested('c2', 'r1', 2), read('c3', 5), requested('c4', 'r2', 3), read('c5', 4)]);
    expect(folded.map((f) => f.alert.id)).toEqual(['c3', 'c2', 'c4']);
    expect(folded[0].ids).toEqual(['c1', 'c3', 'c5']);
    expect(folded[1].ids).toEqual(['c2']);
    expect(folded[2].ids).toEqual(['c4']);
    expect(foldAlerts([])).toEqual([]);
  });

  it('closes every alert of a folded banner at once (D9)', async () => {
    mockCommand('cloud_recovery_alerts', [read('c1', 1), read('c2', 2), read('c3', 3)]);
    const dismissed: string[] = [];
    mockCommand('cloud_recovery_alert_dismiss', (args: Record<string, unknown>) => {
      dismissed.push(String(args.id));
    });
    const store = new AlertsStore();
    await store.load();
    const [banner] = foldAlerts(store.warnings);
    await store.dismissAll(banner.ids);
    expect(dismissed.sort()).toEqual(['c1', 'c2', 'c3']);
    expect(store.alerts).toEqual([]);
  });

  it('warns nobody on the device that read the escrow itself, and keeps its card calm (F6)', async () => {
    mockCommand('cloud_recovery_alerts', [read('c1', 1, true), read('c2', 2), requested('c3', 'r1', 3)]);
    const store = new AlertsStore();
    await store.load();
    expect(store.warnings.map((a) => a.id)).toEqual(['c2', 'c3']);
    expect(store.ownRead('c1')).toBe(true);
    expect(store.ownRead('c2')).toBe(false);
    expect(store.ownRead('nope')).toBe(false);
  });
});
