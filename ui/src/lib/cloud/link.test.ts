// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { readFileSync } from 'node:fs';
import { sentenceKey } from './vaultWords';
import addSource from './LinkAddDevice.svelte?raw';
import newSource from './LinkNewDevice.svelte?raw';
import { describe, expect, it, vi } from 'vitest';
import { mockCommand } from '$lib/core/api';
import {
  ANSWER_WAIT_MS,
  cameFrom,
  doneOutcome,
  leavePage,
  linkErrorKey,
  linkOfPage,
  newCodeHelps,
  NewDeviceLink,
  OldDeviceLink,
  openChatsAfterLink,
  sentOutcome,
  storageWaits,
  timeLeft,
  type LinkDone,
  type LinkStart,
} from '$lib/cloud/link.svelte';

const T = 'ab'.repeat(32);
const shown: LinkStart = {
  t_pub: T,
  words: ['abandon', 'ability', 'able', 'about', 'above', 'absent', 'absorb', 'abstract'],
  uri: `veydan://link/${T}/abandon-ability-able-about-above-absent-absorb-abstract`,
  qr_svg: '<svg/>',
  fingerprint: ['oven', 'humor', 'race', 'kiwi'],
  expires_at: 1_791_000_600,
};
const done: LinkDone = { npub: '3f'.repeat(32), done_sent: true, vault_joined: false };

function refuse(code: string) {
  return () => {
    throw { code, message: code, request_id: null };
  };
}

describe('the new device', () => {
  it('shows the code, waits, and takes the account over when it comes', async () => {
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'waiting', expires_at: shown.expires_at, npub: null });
    const link = new NewDeviceLink();
    await link.begin();
    expect(link.phase).toBe('waiting');
    expect(link.shown?.words).toHaveLength(8);
    await link.poll();
    expect(link.phase).toBe('waiting');

    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', done);
    await link.poll();
    expect(link.phase).toBe('done');
    expect(link.done).toEqual(done);
    expect(link.shown).toBeNull();
    // Nothing more to look at once it is done.
    await link.poll();
    expect(link.phase).toBe('done');
  });

  it('asks for the password of a closed lock and keeps the link between the tries', async () => {
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', refuse('locked'));
    const link = new NewDeviceLink();
    await link.begin();
    await link.poll();
    expect(link.phase).toBe('received');
    expect(link.needsPassword).toBe(true);
    expect(link.error).toBeNull();

    mockCommand('cloud_link_receive', refuse('wrong_password'));
    await link.receive('0000');
    expect(link.phase).toBe('received');
    expect(linkErrorKey(link.error)).toBe('cloud_link_err_wrong_password');

    mockCommand('cloud_link_receive', done);
    await link.receive('4821');
    expect(link.phase).toBe('done');
    expect(link.needsPassword).toBe(false);
  });

  it('offers to go on without a storage that is out of reach, and keeps the link', async () => {
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    for (const [code, key] of [
      ['vault_unreachable', 'cloud_vault_unreachable'],
      ['not_clean', 'cloud_restore_not_clean'],
    ] as const) {
      mockCommand('cloud_link_receive', refuse(code));
      const link = new NewDeviceLink();
      await link.begin();
      await link.poll();
      expect(link.phase).toBe('received');
      expect(link.vaultAway).toBe(true);
      expect(link.needsPassword).toBe(false);
      expect(linkErrorKey(link.error)).toBe(key);

      mockCommand('cloud_link_receive', { ...done, vault_joined: false });
      await link.receive(null, true);
      expect(link.phase).toBe('done');
      expect(link.vaultAway).toBe(false);
      expect(link.done?.vault_joined).toBe(false);
    }
  });

  it('says the code is out of date, and a new start is a new code', async () => {
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'expired', expires_at: shown.expires_at, npub: null });
    const link = new NewDeviceLink();
    await link.begin();
    await link.poll();
    expect(link.phase).toBe('expired');
    mockCommand('cloud_link_start', { ...shown, t_pub: 'cd'.repeat(32) });
    await link.begin();
    expect(link.phase).toBe('waiting');
    expect(link.shown?.t_pub).toBe('cd'.repeat(32));
  });

  it('publishes nothing without the relays and says so', async () => {
    mockCommand('cloud_link_start', refuse('no_relay'));
    const link = new NewDeviceLink();
    await link.begin();
    expect(link.phase).toBe('failed');
    expect(link.shown).toBeNull();
    expect(linkErrorKey(link.error)).toBe('cloud_link_err_no_relay');
    mockCommand('cloud_link_cancel', null);
    await link.cancel();
    expect(link.phase).toBe('idle');
  });
});

describe('the old device', () => {
  it('finds the new device, compares, and sends after the password', async () => {
    const target = { t_pub: T, fingerprint: shown.fingerprint, expires_at: shown.expires_at };
    mockCommand('cloud_link_resolve', target);
    mockCommand('cloud_link_approve', { t_pub: T, expires_at: shown.expires_at });
    const link = new OldDeviceLink();
    await link.resolve(shown.words.join(' '));
    expect(link.phase).toBe('compare');
    expect(link.target?.fingerprint).toEqual(shown.fingerprint);
    await link.approve('4821');
    expect(link.phase).toBe('sent');
  });

  it('keeps the comparison when the password is wrong, and sends nothing on a mismatch', async () => {
    mockCommand('cloud_link_resolve', { t_pub: T, fingerprint: shown.fingerprint, expires_at: shown.expires_at });
    mockCommand('cloud_link_approve', refuse('wrong_password'));
    mockCommand('cloud_link_cancel', null);
    const link = new OldDeviceLink();
    await link.resolve(shown.uri);
    await link.approve('0000');
    expect(link.phase).toBe('compare');
    expect(linkErrorKey(link.error)).toBe('cloud_link_err_wrong_password');
    await link.mismatch();
    expect(link.phase).toBe('mismatch');
    expect(link.target).toBeNull();
    await link.reset();
    expect(link.phase).toBe('input');
  });

  it('keeps the wrap on the relays when it goes back after sending', async () => {
    let cancels = 0;
    mockCommand('cloud_link_resolve', { t_pub: T, fingerprint: shown.fingerprint, expires_at: shown.expires_at });
    mockCommand('cloud_link_approve', { t_pub: T, expires_at: shown.expires_at });
    mockCommand('cloud_link_cancel', () => {
      cancels += 1;
      return null;
    });
    const link = new OldDeviceLink();
    await link.resolve(shown.uri);
    await link.approve('4821');
    expect(link.phase).toBe('sent');
    await link.reset();
    expect(link.phase).toBe('input');
    expect(link.target).toBeNull();
    expect(cancels).toBe(0);
    // Before sending, «Назад» ends the link.
    await link.resolve(shown.uri);
    await link.reset();
    expect(cancels).toBe(1);
  });

  it('says what is wrong with what was typed', async () => {
    const link = new OldDeviceLink();
    await link.resolve('   ');
    expect(link.phase).toBe('input');
    expect(linkErrorKey(link.error)).toBe('cloud_link_err_code');
    for (const [code, key] of [
      ['link_not_found', 'cloud_link_err_not_found'],
      ['link_code', 'cloud_link_err_code'],
      ['no_relay', 'cloud_link_err_no_relay'],
      ['no_host', 'cloud_link_err_own_servers'],
      // What the device link answers when what came is not what this device waits for.
      ['link_update_needed', 'cloud_link_err_update_needed'],
      ['link_kind', 'cloud_link_err_kind'],
      ['link_other_account', 'cloud_link_err_other_account'],
      ['link_code_forged', 'cloud_link_err_forged'],
      ['pq_unsealed', 'cloud_link_err_unsealed'],
    ]) {
      mockCommand('cloud_link_resolve', refuse(code));
      await link.resolve('abandon about');
      expect(link.phase).toBe('input');
      expect(linkErrorKey(link.error)).toBe(key);
    }
  });
});

describe('the helpers of a link', () => {
  it('counts the time left and draws the QR code as an image', () => {
    expect(timeLeft(1000, 400)).toBe('10:00');
    expect(timeLeft(1000, 991)).toBe('0:09');
    expect(timeLeft(1000, 2000)).toBe('0:00');
    expect(linkErrorKey(null)).toBeNull();
    expect(linkErrorKey({ code: 'something_new', message: 'x', request_id: null })).toBeNull();
    // ...and an unknown code ends in the general sentence of the Cloud pages, never in its raw text.
    expect(sentenceKey('something_new')).toBe('cloud_w_unknown');
  });
});

describe('a link that does not go as planned (QA 2026-12-10)', () => {
  it('says plainly that Veydan Cloud was not reached and takes the same link again (F5)', async () => {
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', refuse('transport'));
    const link = new NewDeviceLink();
    await link.begin();
    await link.poll();
    expect(link.phase).toBe('received');
    expect(link.offline).toBe(true);
    // Not a storage gone: going on without it is not offered.
    expect(link.vaultAway).toBe(false);

    mockCommand('cloud_link_receive', refuse('no_host'));
    await link.receive(null);
    expect(link.offline).toBe(true);

    mockCommand('cloud_link_receive', done);
    await link.receive(null);
    expect(link.phase).toBe('done');
    expect(link.offline).toBe(false);
  });

  it('keeps the link under way for the page the gate of the lock gives back, and ends it when the person leaves (F13)', async () => {
    let cancels = 0;
    mockCommand('cloud_link_cancel', () => {
      cancels += 1;
      return null;
    });
    const first = linkOfPage();
    expect(first.resumed).toBe(false);
    first.link.phase = 'signing_in';
    leavePage(first.link, true);
    expect(cancels).toBe(0);
    const back = linkOfPage();
    expect(back.resumed).toBe(true);
    expect(back.link).toBe(first.link);
    // Given back once: the next page has a link of its own.
    expect(linkOfPage().resumed).toBe(false);

    back.link.phase = 'waiting';
    leavePage(back.link, false);
    await Promise.resolve();
    expect(cancels).toBe(1);
    expect(linkOfPage().resumed).toBe(false);

    // A link that is done stays done: left by the person it is not ended again; one not under way and not done is
    // not kept by the gate.
    const ended = new NewDeviceLink();
    ended.phase = 'done';
    leavePage(ended, false);
    expect(linkOfPage().resumed).toBe(false);
    const idle = new NewDeviceLink();
    leavePage(idle, true);
    expect(linkOfPage().resumed).toBe(false);
    expect(cancels).toBe(2);
  });

  it('opens the chats in place of the page of the link, so «Back» does not start a link again (F3)', () => {
    const replaced: string[] = [];
    openChatsAfterLink({ replace: (url: string | URL) => void replaced.push(String(url)) });
    expect(replaced).toEqual(['/messenger']);
  });

  it('says the notes and passwords wait for the storage only where it is so (D5)', async () => {
    const space = (id: string) => id === 'notes' || id === 'pass' || id === 'messenger';
    const chat = (id: string) => id === 'messenger';
    mockCommand('sync_status', { joined: false });
    expect(await storageWaits(false, space)).toBe(true);
    expect(await storageWaits(true, space)).toBe(false);
    expect(await storageWaits(false, chat)).toBe(false);
    mockCommand('sync_status', { joined: true });
    expect(await storageWaits(false, space)).toBe(false);
    mockCommand('sync_status', () => {
      throw { code: 'internal', message: 'x', request_id: null };
    });
    expect(await storageWaits(false, space)).toBe(true);
  });

  it('says the other device is in only on its word, and that it did not answer when it gave none (D8)', async () => {
    mockCommand('cloud_link_resolve', { t_pub: T, fingerprint: shown.fingerprint, expires_at: shown.expires_at });
    mockCommand('cloud_link_approve', { t_pub: T, expires_at: shown.expires_at });
    let polls = 0;
    let answer: string | undefined = 'waiting';
    mockCommand('cloud_link_poll', () => {
      polls += 1;
      return { state: 'idle', expires_at: null, npub: null, sent: answer };
    });
    const link = new OldDeviceLink();
    // Nothing sent yet: nothing to ask.
    await link.watch();
    expect(polls).toBe(0);
    await link.resolve(shown.uri);
    await link.approve('4821');
    expect(link.phase).toBe('sent');
    expect(link.sent).toBe('waiting');
    await link.watch();
    expect(link.sent).toBe('waiting');
    answer = 'taken';
    await link.watch();
    expect(link.sent).toBe('taken');
    // Its word is final: no more asking.
    await link.watch();
    expect(polls).toBe(2);

    await link.reset();
    expect(link.sent).toBe('waiting');
    await link.resolve(shown.uri);
    await link.approve('4821');
    answer = 'unanswered';
    await link.watch();
    expect(link.sent).toBe('unanswered');
    // An older backend says nothing of it: the screen waits.
    const older = new OldDeviceLink();
    await older.resolve(shown.uri);
    await older.approve('4821');
    answer = undefined;
    await older.watch();
    expect(older.sent).toBe('waiting');
  });
});

describe('a confirmation the lock of the account stops (QA 2026-12-10, round 2)', () => {
  it('takes what came already when the page opens, never a new code over it (N1)', async () => {
    let starts = 0;
    let receives = 0;
    mockCommand('cloud_link_start', () => {
      starts += 1;
      return shown;
    });
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', () => {
      receives += 1;
      return done;
    });
    const link = new NewDeviceLink();
    await link.open();
    expect(starts).toBe(0);
    expect(receives).toBe(1);
    expect(link.phase).toBe('done');

    // Nothing held, or nothing known of it: a new code, as before.
    for (const poll of [{ state: 'idle', expires_at: null, npub: null }, refuse('internal')]) {
      mockCommand('cloud_link_poll', poll);
      const fresh = new NewDeviceLink();
      await fresh.open();
      expect(fresh.phase).toBe('waiting');
    }
    expect(starts).toBe(2);
    expect(receives).toBe(1);
  });

  it('goes on with what it received once the gate of the lock opened the device, with no second password (N1)', async () => {
    const passwords: (string | null)[] = [];
    let locked = true;
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_cancel', null);
    mockCommand('cloud_link_receive', (args: { password: string | null }) => {
      passwords.push(args.password);
      if (locked) throw { code: 'locked', message: 'locked', request_id: null };
      return done;
    });
    const first = linkOfPage();
    await first.link.begin();
    await first.link.poll();
    // The vault that came brought the lock of the account: it closed the device in the middle of the take.
    expect(first.link.phase).toBe('received');
    expect(first.link.needsPassword).toBe(true);
    leavePage(first.link, true);

    // The gate asked its password and opened the device; the page comes back.
    locked = false;
    const back = linkOfPage();
    expect(back.resumed).toBe(true);
    await back.link.resume();
    expect(back.link.phase).toBe('done');
    expect(back.link.needsPassword).toBe(false);
    expect(passwords).toEqual([null, null]);
  });

  it('waits for a take under way when the page comes back, and asks nothing more of a take that went (N1)', async () => {
    let release: (value: LinkDone) => void = () => {};
    let receives = 0;
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', () => {
      receives += 1;
      return new Promise<LinkDone>((resolve) => (release = resolve));
    });
    const link = new NewDeviceLink();
    link.phase = 'received';
    const taking = link.receive(null);
    expect(link.phase).toBe('signing_in');
    const resuming = link.resume();
    release(done);
    await taking;
    await resuming;
    expect(link.phase).toBe('done');
    expect(receives).toBe(1);
  });

  it('offers the same link again when a take fails and this device still holds what came (N1)', async () => {
    mockCommand('cloud_link_start', shown);
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', refuse('internal'));
    const link = new NewDeviceLink();
    await link.begin();
    await link.poll();
    expect(link.phase).toBe('received');
    expect(link.held).toBe(true);
    expect(link.offline).toBe(false);
    expect(link.vaultAway).toBe(false);

    mockCommand('cloud_link_receive', done);
    await link.receive(null);
    expect(link.phase).toBe('done');
    expect(link.held).toBe(false);

    // What came is gone: only a new code is left to offer.
    mockCommand('cloud_link_poll', { state: 'idle', expires_at: null, npub: null });
    mockCommand('cloud_link_receive', refuse('internal'));
    const gone = new NewDeviceLink();
    gone.phase = 'received';
    await gone.receive(null);
    expect(gone.held).toBe(false);
  });

  it('keeps the link of a page built again where it stands, and ends it when the person leaves (N1)', async () => {
    let cancels = 0;
    mockCommand('cloud_link_cancel', () => {
      cancels += 1;
      return null;
    });
    const page = linkOfPage();
    page.link.phase = 'received';
    leavePage(page.link, true);
    expect(cancels).toBe(0);
    const again = linkOfPage();
    expect(again.link).toBe(page.link);
    leavePage(again.link, false);
    await Promise.resolve();
    expect(cancels).toBe(1);
  });
});

describe('a link that is done when the app locks (QA 2026-12-10, round 3)', () => {
  it('shows the page that comes back after the unlock as done, and never starts a new code (N1b)', async () => {
    let starts = 0;
    let cancels = 0;
    mockCommand('cloud_link_start', () => {
      starts += 1;
      return shown;
    });
    mockCommand('cloud_link_cancel', () => {
      cancels += 1;
      return null;
    });
    mockCommand('cloud_link_poll', { state: 'received', expires_at: shown.expires_at, npub: done.npub });
    mockCommand('cloud_link_receive', done);
    const page = linkOfPage();
    await page.link.open();
    expect(page.link.phase).toBe('done');
    // The app locks on the page of success: the gate takes the page away where it stands.
    leavePage(page.link, true);
    // The unlock builds the page again; the backend holds no link any more.
    mockCommand('cloud_link_poll', { state: 'idle', expires_at: null, npub: null });
    const back = linkOfPage();
    expect(back.resumed).toBe(true);
    expect(back.link).toBe(page.link);
    await back.link.resume();
    expect(back.link.phase).toBe('done');
    expect(back.link.done).toEqual(done);
    expect(back.link.shown).toBeNull();
    // Locked and unlocked again: still the same page, still done.
    leavePage(back.link, true);
    const again = linkOfPage();
    expect(again.link).toBe(page.link);
    expect(again.link.phase).toBe('done');
    expect(starts).toBe(0);
    // The person leaves it: nothing is ended, and the next page is a link of its own.
    leavePage(again.link, false);
    await Promise.resolve();
    expect(cancels).toBe(0);
    expect(linkOfPage().resumed).toBe(false);
  });
});

describe('the sending device whose word never comes (QA 2026-12-10, round 2)', () => {
  it('says the other did not answer once the wait it promised is over, and still shows a late word (D8)', async () => {
    vi.useFakeTimers({ now: new Date('2026-12-10T12:00:00Z') });
    try {
      mockCommand('cloud_link_resolve', { t_pub: T, fingerprint: shown.fingerprint, expires_at: shown.expires_at });
      mockCommand('cloud_link_approve', { t_pub: T, expires_at: shown.expires_at });
      let answer: string = 'waiting';
      let polls = 0;
      mockCommand('cloud_link_poll', () => {
        polls += 1;
        return { state: 'idle', expires_at: null, npub: null, sent: answer };
      });
      const link = new OldDeviceLink();
      await link.resolve(shown.uri);
      await link.approve('4821');
      // As the page of «Добавить устройство» does: one look every two seconds.
      const timer = setInterval(() => void link.watch(), 2000);
      try {
        await vi.advanceTimersByTimeAsync(ANSWER_WAIT_MS - 2000);
        expect(link.sent).toBe('waiting');
        await vi.advanceTimersByTimeAsync(2000);
        expect(link.sent).toBe('unanswered');
        // The backend keeps the wrap for ten minutes: still listened for, a late word shows it took it.
        answer = 'taken';
        await vi.advanceTimersByTimeAsync(2000);
        expect(link.sent).toBe('taken');
        const asked = polls;
        await vi.advanceTimersByTimeAsync(10_000);
        expect(polls).toBe(asked);

        // A backend that cannot be asked at all: the clock of the screen still ends the wait.
        await link.reset();
        mockCommand('cloud_link_poll', refuse('internal'));
        await link.resolve(shown.uri);
        await link.approve('4821');
        expect(link.sent).toBe('waiting');
        await vi.advanceTimersByTimeAsync(ANSWER_WAIT_MS);
        expect(link.sent).toBe('unanswered');
      } finally {
        clearInterval(timer);
      }
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('the screens of a link (QA 2026-12-10)', () => {
  it('take the words the field holds at the tap of «Next», and never wait for the field to enable it (D7)', () => {
    expect(addSource).toContain('bind:this={field}');
    expect(addSource).toContain('input = field?.value ?? input;');
    expect(addSource).not.toContain("!input.trim()}");
  });

  it('show the other device in only on its word, and offer to start again when it gave none (D8)', () => {
    expect(addSource).toContain('link.watch()');
    expect(addSource).toContain("link.sent === 'taken'");
    expect(addSource).toContain("link.sent === 'unanswered'");
  });

  it('call a link on a device signed in already its confirmation, from the screens that exist (F4, D5)', () => {
    // The page of the route, read as text: a module test does not import a route.
    const pageSource = readFileSync(new URL('../../routes/cloud/link/+page.svelte', import.meta.url), 'utf8');
    expect(pageSource).toContain("linkScreen.confirming ? $t('cloud_link_confirm_title') : $t('cloud_link_new_title')");
    expect(newSource).toContain('cloud_link_confirm_hint');
    expect(newSource).toContain('cloud_link_confirm_done_title');
    expect(newSource).toContain('openChatsAfterLink()');
    expect(newSource).toContain('leavePage(link, appLock.gated || !leaving)');
  });

  it('take what came when the page opens, go on after the gate of the lock, and take a held link again (N1)', () => {
    expect(newSource).toContain('link.open()');
    expect(newSource).toContain('link.resume()');
    expect(newSource).toContain('{:else if link.held}');
    // A page built where it stands is not left: only a navigation to another page ends the link.
    expect(newSource).toContain('onNavigate(');
  });
});

describe('what a link says of the protection key (task 11 of the review of 2026-12-12)', () => {
  const base: LinkDone = { npub: '3f'.repeat(32), done_sent: true, vault_joined: true };

  it('calls a device signed in already confirmed only when the key is in place', () => {
    // The answers of `cloud_link_receive` as crates/cloud/src/link.rs gives them (link_tests.rs:
    // a_device_signed_in_already_is_confirmed_by_a_link_only_when_the_key_comes and its neighbours).
    expect(doneOutcome({ ...base, pq_installed: true, pq_refused: null, unconfirmed: null, unconfirmed_unknown: false }, true)).toBe('confirmed');
    // The other device is itself to be confirmed, or an app of 5.2.x: version 1 came, no key.
    expect(doneOutcome({ ...base, pq_installed: false, pq_refused: null, unconfirmed: 1, unconfirmed_unknown: false }, true)).toBe('key_missing');
    // No key came and the servers did not answer: the key did not come all the same.
    expect(doneOutcome({ ...base, pq_installed: false, pq_refused: null, unconfirmed: null, unconfirmed_unknown: true }, true)).toBe('key_missing');
    // A key came that the record of the account disowns: the other device holds an earlier one.
    for (const word of ['pq_generation_stale', 'pq_generation_conflict']) {
      expect(doneOutcome({ ...base, pq_installed: false, pq_refused: word, unconfirmed: 2 }, true)).toBe('key_refused');
    }
    // A key that came not sealed to this device, or that this device failed to keep: it did not come, as far as the person can act.
    expect(doneOutcome({ ...base, pq_installed: false, pq_refused: 'pq_unsealed', unconfirmed: 1 }, true)).toBe('key_missing');
    // Nothing says the device is left to be confirmed, nor that a key came: signed in, never «confirmed».
    expect(doneOutcome({ ...base, pq_installed: false, pq_refused: null, unconfirmed: null, unconfirmed_unknown: false }, true)).toBe('signed_in');
    expect(doneOutcome(base, true)).toBe('signed_in');
  });

  it('signs a new device in, and says when it is left to be confirmed', () => {
    expect(doneOutcome({ ...base, pq_installed: true }, false)).toBe('signed_in');
    expect(doneOutcome({ ...base, pq_installed: false, unconfirmed: 1 }, false)).toBe('signed_in_unconfirmed');
    expect(doneOutcome({ ...base, pq_installed: false, pq_refused: 'pq_generation_stale', unconfirmed: 2 }, false)).toBe('signed_in_unconfirmed');
    // Servers that did not answer say nothing either way (S17).
    expect(doneOutcome({ ...base, pq_installed: false, unconfirmed: null, unconfirmed_unknown: true }, false)).toBe('signed_in');
  });

  it('lets the sending device say whether the key went, and why not', () => {
    const sent = { t_pub: T, expires_at: shown.expires_at, purpose: 'account' as const };
    expect(sentOutcome({ ...sent, pq_sent: true, sealed: true, needs_confirm: false })).toBe('with_key');
    // An app of now on the other side, and this device itself to be confirmed.
    expect(sentOutcome({ ...sent, pq_sent: false, sealed: true, needs_confirm: true })).toBe('no_key_here');
    // An app of before 5.3.0 on the other side.
    expect(sentOutcome({ ...sent, pq_sent: false, sealed: false, needs_confirm: true })).toBe('no_key_old');
    // An account without the protection.
    expect(sentOutcome({ ...sent, pq_sent: false, sealed: true, needs_confirm: false })).toBe('plain');
    expect(sentOutcome(null)).toBe('plain');
  });

  it('keeps what the backend said went, and forgets it with the next code', async () => {
    mockCommand('cloud_link_resolve', { t_pub: T, fingerprint: shown.fingerprint, expires_at: shown.expires_at });
    mockCommand('cloud_link_approve', { t_pub: T, expires_at: shown.expires_at, purpose: 'account', pq_sent: false, sealed: true, needs_confirm: true });
    const link = new OldDeviceLink();
    await link.resolve(shown.uri);
    await link.approve(null);
    expect(sentOutcome(link.sentAs)).toBe('no_key_here');
    await link.reset();
    await link.resolve(shown.uri);
    expect(link.sentAs).toBeNull();
  });

  it('words the refusals of a confirmation the sending device cannot give', () => {
    const word = (code: string) => linkErrorKey({ code, message: code, request_id: null });
    expect(word('pq_needs_confirm')).toBe('cloud_link_err_needs_confirm');
    expect(word('pq_off')).toBe('cloud_link_err_pq_off');
    expect(word('pq_generation_stale')).toBe('cloud_link_key_refused_text');
    expect(word('pq_generation_conflict')).toBe('cloud_link_key_refused_text');
  });

  it('reads the answer on the done page and tells the sending page what went', () => {
    expect(newSource).toContain('doneOutcome(link.done, confirming)');
    expect(newSource).toContain("outcome === 'confirmed' ? $t('cloud_link_confirm_done_title')");
    expect(addSource).toContain('sentOutcome(link.sentAs)');
  });
});

describe('a link that cannot work here (tasks 10 and 17 of the review of 2026-12-12)', () => {
  it('offers no new code for a refusal a new code does not cure', () => {
    const e = (code: string) => ({ code, message: code, request_id: null });
    // The user's own servers: `project_relays` refuses every code (crates/messenger/runtime/src/tempkey.rs).
    expect(newCodeHelps(e('no_host'))).toBe(false);
    expect(newCodeHelps(e('messenger_stopped'))).toBe(false);
    expect(newCodeHelps(e('not_supported'))).toBe(false);
    for (const code of ['no_relay', 'link_expired', 'storage', 'unknown']) expect(newCodeHelps(e(code))).toBe(true);
    expect(newCodeHelps(null)).toBe(true);
    expect(newSource).toContain('newCodeHelps(link.error)');
  });

  it('leads «Back» of «Add a device» where the person came from', () => {
    const here = '/cloud/add-device';
    const at = (path: string) => new URL(path, 'http://localhost');
    expect(cameFrom(at('/messenger'), here, '/cloud')).toBe('/messenger');
    expect(cameFrom(at('/cloud?section=sync'), here, '/cloud')).toBe('/cloud?section=sync');
    // Opened directly, or after a reload: the page of the cloud.
    expect(cameFrom(null, here, '/cloud')).toBe('/cloud');
    expect(cameFrom(undefined, here, '/cloud')).toBe('/cloud');
    expect(cameFrom(at(here), here, '/cloud')).toBe('/cloud');
    const pageSource = readFileSync(new URL('../../routes/cloud/add-device/+page.svelte', import.meta.url), 'utf8');
    expect(pageSource).toContain('cameFrom(from?.url, HERE');
    expect(pageSource).toContain('<LinkAddDevice doneHref={back} />');
  });
});
