// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { mockCommand } from '$lib/core/api';
import { accessWordKey } from '$lib/cloud/accessWords';
import { refusalText, sentenceKey } from '$lib/cloud/vaultWords';
import type { CloudRecoveryInfo, CloudRecoveryKeyIssued, CloudRecoveryKeyStatus } from '$lib/cloud/api';
import { WAITS_BY_ITSELF_SECS, asksAnew, confirmedWay, issueWords, keyElsewhere, peopleSilent, recoveryRefusal, waitingLine, wordsActions, wordsAgain, wordsFinal, wordsHereLine } from '$lib/cloud/recoveryKey';

const shown: CloudRecoveryKeyIssued = { words: 'one two three', generation: 2, token: 'ab'.repeat(32) };
const refusal = (code: string) => ({ code, message: '', request_id: null });

/** The command as the backend answers it: refused with `code` until the call carries `anyway`. */
function refusedUntilAnyway(command: string, code: string): Array<Record<string, unknown>> {
  const calls: Array<Record<string, unknown>> = [];
  mockCommand(command, (args: Record<string, unknown>) => {
    calls.push(args);
    if (args.anyway !== true) throw refusal(code);
    return shown;
  });
  return calls;
}

describe('the issue of the Recovery Key', () => {
  // An account with words and no trusted people: vcloud knows of no recovery, so nothing on the page
  // said «issued elsewhere» before the call. The storage knows, and the call is refused.
  it('offers «Issue anew» after the first issue itself is refused, and the next try carries the word', async () => {
    const calls = refusedUntilAnyway('cloud_recovery_key_show_once', 'issued_elsewhere');
    const first = await issueWords('setup', '4821', false);
    expect(first).toEqual({ anew: refusal('issued_elsewhere') });
    const second = await issueWords('setup', '4821', true);
    expect(second).toEqual({ shown });
    expect(calls).toEqual([
      { current: '4821', anyway: false, again: null },
      { current: '4821', anyway: true, again: null },
    ]);
  });

  // Round 8: the row may be behind the app — the words it offers to show once more were put in force meanwhile.
  // The call names them by the token of the status the row was drawn from, so the backend shows those very words
  // or refuses (`reissue_not_prepared`): never other words in their place.
  it('asks for the words that wait by their token, and for new words without one', async () => {
    const waits = { issued: true, generation: 2, escrow_written_at: null, lock_recovery_version: null, words_prepared: true, words_confirmed: true, words_token: shown.token };
    expect(wordsAgain(waits)).toBe(shown.token);
    expect(wordsAgain({ ...waits, words_prepared: false })).toBe(null);
    expect(wordsAgain({ ...waits, words_token: undefined })).toBe(null);
    expect(wordsAgain(null)).toBe(null);
    for (const [what, command] of [['setup', 'cloud_recovery_key_show_once'], ['reissue', 'cloud_recovery_key_reissue']] as const) {
      const calls: Array<Record<string, unknown>> = [];
      mockCommand(command, (args: Record<string, unknown>) => {
        calls.push(args);
        if (args.again && args.again !== shown.token) throw refusal('reissue_not_prepared');
        return shown;
      });
      expect(await issueWords(what, '4821', false, wordsAgain(waits))).toEqual({ shown });
      // They wait no more: the refusal is told as it is (the screen reads the status again), and is no «issue anew».
      await expect(issueWords(what, '4821', false, 'cd'.repeat(32))).rejects.toEqual(refusal('reissue_not_prepared'));
      expect(await issueWords(what, '4821', false)).toEqual({ shown });
      expect(calls.map((c) => c.again)).toEqual([shown.token, 'cd'.repeat(32), null]);
    }
  });

  it('offers the same to a reissue beside two copies, and to one on a device whose words were replaced', async () => {
    for (const code of ['escrow_full', 'issued_elsewhere']) {
      const calls = refusedUntilAnyway('cloud_recovery_key_reissue', code);
      expect(await issueWords('reissue', null, false)).toEqual({ anew: refusal(code) });
      expect(await issueWords('reissue', null, true)).toEqual({ shown });
      expect(calls.map((c) => c.anyway)).toEqual([false, true]);
    }
  });

  it('tells any other refusal, and one of a call that carried the word already, as it is', async () => {
    mockCommand('cloud_recovery_key_show_once', () => {
      throw refusal('wrong_password');
    });
    await expect(issueWords('setup', 'nope', false)).rejects.toEqual(refusal('wrong_password'));
    mockCommand('cloud_recovery_key_show_once', () => {
      throw refusal('issued_elsewhere');
    });
    await expect(issueWords('setup', '4821', true)).rejects.toEqual(refusal('issued_elsewhere'));
    expect(asksAnew(refusal('reissue_pending'))).toBe(false);
  });

  it('says both refusals with the words of «issued on another device»', () => {
    const tr = (key: string) => key;
    expect(recoveryRefusal(refusal('issued_elsewhere'), tr)).toBe('cloud_recovery_elsewhere');
    expect(recoveryRefusal(refusal('escrow_full'), tr)).toBe('cloud_recovery_elsewhere');
  });
});

describe('an unknown refusal of the words', () => {
  it('is the general sentence, not the text of the developer', () => {
    const tr = (key: string) => key;
    expect(recoveryRefusal({ code: 'brand_new_code', message: 'developer text', request_id: null }, tr)).toBe('cloud_w_unknown');
  });
});

describe('the row of the Recovery Key', () => {
  const status: CloudRecoveryKeyStatus = {
    issued: false,
    generation: 0,
    escrow_written_at: null,
    lock_recovery_version: null,
    words_prepared: false,
    words_confirmed: false,
  };
  const configured: CloudRecoveryInfo = { configured: true, k: 2, n: 3, generation: 1 };
  /** The time of the screen, unix seconds: no test reads the clock. */
  const NOW = 1_800_000_000;

  // M1 of round 4: words the person confirmed that open nothing yet. The row used to say «this finishes by
  // itself» whatever the confirmation was stuck on, and the person could destroy the old paper.
  it('tells words confirmed that need the person from those the app finishes by itself', () => {
    const confirmed = (stuck?: string | null): CloudRecoveryKeyStatus => ({ ...status, issued: true, words_prepared: true, words_confirmed: true, words_confirmed_stuck: stuck });
    expect(confirmedWay(null, NOW)).toBe(null);
    expect(confirmedWay({ ...status, words_prepared: true }, NOW)).toBe(null);
    // Nothing failed yet, the trusted people have not answered, the network, a server that failed: by itself.
    for (const code of [undefined, null, 'shares_not_acked', 'transport', 'offline', 'storage', 'locked', 'internal', 'busy', 'auth_expired', 'pq_unsettled']) {
      expect(confirmedWay(confirmed(code), NOW)).toBe('wait');
    }
    // The secret of the lock again, the words once more, and what nobody named: the person is told, never «by itself».
    for (const code of ['reissue_secret_needed', 'reissue_confirm_again', 'recovery_reissue_first', 'pq_needs_confirm', 'a_code_of_a_later_build']) {
      expect(confirmedWay(confirmed(code), NOW)).toBe('retry');
    }
    // No room beside the words of another device: cancel, then issue anew.
    expect(confirmedWay(confirmed('escrow_full'), NOW)).toBe('anew');
    // A stale code of words that are not confirmed any more says nothing.
    expect(confirmedWay({ ...status, words_confirmed_stuck: 'escrow_full' }, NOW)).toBe(null);
  });

  // M1 of round 5: «it finishes by itself» may be for ever — the acks of the trusted people need k of them, and
  // fewer may be left. Past a day the same code is a thing for the person: the row offers the way on.
  it('stops saying «it finishes by itself» of a confirmation that waits for longer than a day', () => {
    const since = (code: string, ago: number): CloudRecoveryKeyStatus => ({
      ...status,
      issued: true,
      words_prepared: true,
      words_confirmed: true,
      words_confirmed_stuck: code,
      words_confirmed_stuck_since: NOW - ago,
    });
    for (const code of ['transport', 'storage', 'internal']) {
      expect(confirmedWay(since(code, 60), NOW)).toBe('wait');
      expect(confirmedWay(since(code, WAITS_BY_ITSELF_SECS), NOW)).toBe('wait');
      expect(confirmedWay(since(code, WAITS_BY_ITSELF_SECS + 1), NOW)).toBe('retry');
      expect(confirmedWay(since(code, 30 * WAITS_BY_ITSELF_SECS), NOW)).toBe('retry');
    }
    // Before the replace the old words open the account, and the row that needs the person says so.
    const waited = since('transport', 2 * WAITS_BY_ITSELF_SECS);
    expect(wordsFinal(waited)).toBe(false);
    expect(waitingLine(confirmedWay(waited, NOW), wordsFinal(waited), peopleSilent(waited))).toBe('cloud_recovery_words_stuck');
    // A backend that names no time (an older one) is believed as before.
    expect(confirmedWay({ ...waited, words_confirmed_stuck_since: undefined }, NOW)).toBe('wait');
  });

  // Rounds 6 and 7: «try again or issue new words» helps nothing while the trusted people do not answer — the row
  // names what does (the people are turned off, or the words cancelled). Their silence is counted by its own two
  // times, the first try that met it and the latest: a start without the network in between restarts nothing.
  it('says that the trusted people do not answer once two tries a day apart ended so, whatever ended between', () => {
    const DAY = WAITS_BY_ITSELF_SECS;
    const people = (code: string, first?: number, last?: number, more: Partial<CloudRecoveryKeyStatus> = {}): CloudRecoveryKeyStatus => ({
      ...status,
      issued: true,
      words_prepared: true,
      words_confirmed: true,
      words_confirmed_stuck: code,
      words_confirmed_stuck_since: NOW - 60,
      words_confirmed_people_since: first,
      words_confirmed_people_last: last,
      ...more,
    });
    const line = (s: CloudRecoveryKeyStatus) => waitingLine(confirmedWay(s, NOW), wordsFinal(s), peopleSilent(s));
    // One such try, or tries less than a day apart: it may still finish by itself.
    expect(line(people('shares_not_acked', NOW - 60, NOW - 60))).toBe('cloud_recovery_pending');
    expect(line(people('shares_not_acked', NOW - DAY + 1, NOW))).toBe('cloud_recovery_pending');
    // The age of the code alone decides nothing while the people were asked within a day.
    expect(line(people('shares_not_acked', NOW - 60, NOW - 60, { words_confirmed_stuck_since: NOW - 3 * DAY }))).toBe('cloud_recovery_pending');
    // Round 8: the people were last asked more than a day ago — every try of the app since ended before it reached
    // them (the network), so «it finishes by itself» would be said for good. Nothing says that the people are
    // silent either: the row needs the person, whose own try reaches them («try again»), not the line of the people.
    const unasked = people('shares_not_acked', NOW - 5 * DAY, NOW - 5 * DAY + 60);
    expect(peopleSilent(unasked)).toBe(false);
    expect(confirmedWay(unasked, NOW)).toBe('retry');
    expect(line(unasked)).toBe('cloud_recovery_words_stuck');
    expect(confirmedWay(people('shares_not_acked', NOW - DAY - 60, NOW - DAY), NOW)).toBe('wait');
    expect(confirmedWay(people('shares_not_acked', NOW - DAY - 61, NOW - DAY - 1), NOW)).toBe('retry');
    expect(line(people('transport', NOW - 2 * DAY, NOW - DAY - 1))).toBe('cloud_recovery_words_stuck');
    // A status without the times of the people (an older one) is believed by the age of the code, as any other.
    expect(line(people('shares_not_acked', undefined, undefined, { words_confirmed_stuck_since: NOW - 3 * DAY }))).toBe('cloud_recovery_words_stuck');
    expect(line(people('shares_not_acked'))).toBe('cloud_recovery_pending');
    // A day apart: it needs the person, and the row says what helps.
    const silent = people('shares_not_acked', NOW - DAY, NOW);
    expect(confirmedWay(silent, NOW)).toBe('retry');
    expect(line(silent)).toBe('cloud_recovery_words_people');
    // The latest try ended on the network or a busy server: the people are no nearer to answering.
    for (const code of ['transport', 'busy', 'auth_expired', 'internal']) {
      expect(line(people(code, NOW - 3 * DAY, NOW - DAY))).toBe('cloud_recovery_words_people');
      expect(line(people(code, NOW - 3 * DAY, NOW - DAY, { words_confirmed_stuck_since: NOW - 2 * DAY }))).toBe('cloud_recovery_words_people');
    }
    // What needs the person's own step is said first.
    expect(line(people('reissue_secret_needed', NOW - 3 * DAY, NOW))).toBe('cloud_recovery_words_stuck');
    // The people were turned off and the words never stood in the storage: the row says to confirm them again.
    const again = people('reissue_confirm_again');
    expect(confirmedWay(again, NOW)).toBe('retry');
    expect(line(again)).toBe('cloud_recovery_words_stuck');
    // Never after the replace: the shares went before it.
    expect(peopleSilent(people('shares_not_acked', NOW - 3 * DAY, NOW, { words_final: true }))).toBe(false);
    expect(peopleSilent(null)).toBe(false);
  });

  // B1 of round 5: after the replace the old words may open nothing, and the new ones are never given up. The
  // row must not say «keep the old words: they still open the account», nor offer a cancel or «issue anew».
  it('never tells of words that replaced the others that the old ones still open the account', () => {
    const final = (stuck?: string | null): CloudRecoveryKeyStatus => ({
      ...status,
      issued: true,
      words_prepared: true,
      words_confirmed: true,
      words_confirmed_stuck: stuck,
      words_final: true,
    });
    expect(wordsFinal(null)).toBe(false);
    expect(wordsFinal({ ...status, words_final: true })).toBe(false);
    expect(wordsFinal(final())).toBe(true);
    for (const code of ['reissue_secret_needed', 'a_code_of_a_later_build', 'escrow_full', 'issued_elsewhere']) {
      const way = confirmedWay(final(code), NOW);
      expect(way).toBe('retry');
      expect(waitingLine(way, wordsFinal(final(code)))).toBe('cloud_recovery_words_final');
    }
    // What the app finishes by itself is said as before.
    expect(waitingLine(confirmedWay(final('transport'), NOW), true)).toBe('cloud_recovery_pending');
    expect(waitingLine(confirmedWay(final(), NOW), true)).toBe('cloud_recovery_pending');
  });

  it('says of stuck words that they are not in force, in a line of its own', () => {
    expect(waitingLine(null)).toBe('cloud_recovery_words_wait');
    expect(waitingLine('wait')).toBe('cloud_recovery_pending');
    expect(waitingLine('retry')).toBe('cloud_recovery_words_stuck');
    expect(waitingLine('anew')).toBe('cloud_recovery_words_stuck');
    expect(waitingLine(null, true)).toBe('cloud_recovery_words_wait');
    expect(waitingLine('retry', true)).toBe('cloud_recovery_words_final');
  });

  it('says «issued on another device» by what vcloud knows, or once the device learnt its words were replaced', () => {
    expect(keyElsewhere(null, configured)).toBe(false);
    expect(keyElsewhere(status, null)).toBe(false);
    expect(keyElsewhere(status, configured)).toBe(true);
    expect(keyElsewhere({ ...status, issued: true }, configured)).toBe(false);
    expect(keyElsewhere({ ...status, issued: true, replaced_elsewhere: true }, null)).toBe(true);
  });

  // F2 of the QA of 2026-12-10: a device the account was brought to said «not issued» of words the account has.
  it('says «issued on another device» when another device of the account says in its card that it wrote the words', () => {
    expect(keyElsewhere({ ...status, words_elsewhere: true }, null)).toBe(true);
    expect(keyElsewhere({ ...status, issued: true, words_elsewhere: true }, null)).toBe(false);
  });
});

// Round 4: while the account has not settled on the protection key of this device, the words flow is refused with
// `pq_unsettled`. It may last long; nothing is lost, and a try of the person fails with the same code.
describe('words that wait for the protection of this device', () => {
  const NOW = 1_800_000_000;
  const stuck = (ago: number): CloudRecoveryKeyStatus => ({
    issued: true, generation: 1, escrow_written_at: null, lock_recovery_version: null,
    words_prepared: true, words_confirmed: true, words_confirmed_stuck: 'pq_unsettled', words_confirmed_stuck_since: NOW - ago,
  });

  it('has a sentence of its own at every entry point, never the generic one', () => {
    const tr = (key: string) => key;
    const e = { code: 'pq_unsettled', message: '', request_id: null };
    // Making the words (prepare, prepare anyway: both end in `recoveryRefusal`) and the sentence map.
    expect(recoveryRefusal(e, tr)).toBe('cloud_w_pq_unsettled_words');
    // Any other refusal of the module (the vault card, the link, a restore) keeps the general sentence, with no words in it.
    expect(accessWordKey('pq_unsettled')).toBe('cloud_w_pq_unsettled');
    expect(sentenceKey('pq_unsettled')).toBe('cloud_w_pq_unsettled');
    // The vault card words its refusals through `refusalText`: the general sentence too, never the unknown one.
    expect(refusalText(e, tr)).toBe('cloud_w_pq_unsettled');
    // Words confirmed and waiting: under a day and past it.
    expect(waitingLine(confirmedWay(stuck(60), NOW), false, false, 'pq_unsettled')).toBe('cloud_recovery_words_unsettled');
    expect(waitingLine(confirmedWay(stuck(2 * WAITS_BY_ITSELF_SECS), NOW), false, false, 'pq_unsettled')).toBe('cloud_recovery_words_unsettled');
    // Another code under a day keeps its own line.
    expect(waitingLine('wait', false, false, 'transport')).toBe('cloud_recovery_pending');
  });

  it('is not turned into «retry» past a day', () => {
    expect(confirmedWay(stuck(WAITS_BY_ITSELF_SECS), NOW)).toBe('wait');
    expect(confirmedWay(stuck(WAITS_BY_ITSELF_SECS + 1), NOW)).toBe('unsettled');
    expect(confirmedWay(stuck(30 * WAITS_BY_ITSELF_SECS), NOW)).toBe('unsettled');
    // Without the time of the first try it is believed to pass by itself.
    expect(confirmedWay({ ...stuck(0), words_confirmed_stuck_since: undefined }, NOW)).toBe('wait');
  });

  it('keeps cancel and offers no try that fails with the same code', () => {
    expect(wordsActions('unsettled', false)).toEqual({ cancel: true, anew: false, show: false, secret: false });
    expect(wordsActions('wait', false)).toEqual({ cancel: true, anew: false, show: true, secret: true });
    expect(wordsActions('retry', false).show).toBe(true);
    expect(wordsActions('anew', false)).toEqual({ cancel: true, anew: true, show: false, secret: false });
    expect(wordsActions('retry', true).cancel).toBe(false);
  });
});

// What Rust lets pass by itself in the words flow now reaches the page as its own code: each has a sentence, never the unknown one.
describe('the codes that pass through from Rust in the words flow', () => {
  it('have a sentence each', () => {
    const tr = (key: string) => key;
    const missing: string[] = [];
    for (const code of ['shares_not_acked', 'transport', 'offline', 'no_host', 'no_relay', 'storage', 'internal', 'busy', 'auth_expired', 'rate_limited', 'locked', 'messenger_stopped', 'escrow_not_stored', 'escrow_changed', 'pq_unsettled']) {
      missing.push(...(recoveryRefusal({ code, message: '', request_id: null }, tr) === 'cloud_w_unknown' ? [code] : []));
    }
    expect(missing).toEqual([]);
  });
});

describe('rate_limited, transport and storage in the words flow', () => {
  it('each has its own specific sentence', () => {
    const tr = (key: string) => key;
    const of = (code: string) => recoveryRefusal({ code, message: '', request_id: null }, tr);
    expect(of('rate_limited')).toBe('cloud_err_rate_limited');
    expect(of('transport')).toBe('cloud_err_no_host');
    expect(of('storage')).toBe('cloud_w_words_storage');
    for (const code of ['rate_limited', 'transport', 'storage']) expect(of(code)).not.toBe('cloud_w_unknown');
    expect(of('storage')).not.toBe('cloud_err_storage');
  });
});

describe('what is said of the words in force on this device (N3 of the second QA of 2026-12-10)', () => {
  const status = (words_issued_at: number | null) => ({ words_issued_at }) as CloudRecoveryKeyStatus;

  it('gives the date of words issued on this device', () => {
    expect(wordsHereLine(status(1_765_000_000), false)).toEqual({ key: 'cloud_recovery_issued', date: 1_765_000_000 });
    expect(wordsHereLine(status(1_765_000_000), true)).toEqual({ key: 'cloud_recovery_issued', date: 1_765_000_000 });
  });

  it('says a device restored by the 12 words was restored by the words in force, never that they were issued here', () => {
    expect(wordsHereLine(status(null), true)).toEqual({ key: 'cloud_recovery_restored_here', date: null });
    expect(wordsHereLine(null, true)).toEqual({ key: 'cloud_recovery_restored_here', date: null });
  });

  it('says only that the words in force stay valid where it knows no more (a link, an older build)', () => {
    expect(wordsHereLine(status(null), false)).toEqual({ key: 'cloud_recovery_in_force', date: null });
    expect(wordsHereLine(null, false)).toEqual({ key: 'cloud_recovery_in_force', date: null });
  });

  // №3 of the review of 2026-12-12, the review of the seams: the words of this device were replaced on another one, and the
  // screen of the protection counts the words in force by that device's card. Their date here, or the restore by them, is
  // not what is in force.
  it('names neither the date nor the restore of words of this device replaced on another one', () => {
    const replaced = { words_issued_at: 1_765_000_000, replaced_elsewhere: true } as CloudRecoveryKeyStatus;
    expect(wordsHereLine(replaced, false)).toEqual({ key: 'cloud_recovery_in_force', date: null });
    expect(wordsHereLine(replaced, true)).toEqual({ key: 'cloud_recovery_in_force', date: null });
  });
});
