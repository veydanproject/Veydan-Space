// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The 12 words on the mandatory screen of the protection (pq-plan.md D30, row 213): where they stand and what the form
// says, from what the messenger says of the words of now and the status of the Recovery Key.

import { describe, expect, it } from 'vitest';
import type { CloudRecoveryKeyStatus } from '$lib/cloud/api';
import { pqWordsForm, pqWordsView, pqWordsWhat, type PqWordsState } from '$lib/cloud/pqWords';
import { WAITS_BY_ITSELF_SECS } from '$lib/cloud/recoveryKey';

const NOW = 1_800_000_000;
const none: CloudRecoveryKeyStatus = { issued: false, generation: 0, escrow_written_at: null, lock_recovery_version: null, words_prepared: false, words_confirmed: false };
const status = (over: Partial<CloudRecoveryKeyStatus>): CloudRecoveryKeyStatus => ({ ...none, ...over });
/** Words issued on this device before 5.3.0: the escrow holds no secret of the protection. */
const old = status({ issued: true, generation: 1, escrow_written_at: NOW - 86_400 * 200 });
const state = (over: Partial<PqWordsState>): PqWordsState => ({ kept: false, confirmed: false, shown: false, status: old, failed: false, ...over });
const keys = (f: ReturnType<typeof pqWordsForm>) => f.lines.map((l) => l.key);

describe('where the words of the screen stand', () => {
  it('only says the words are kept when they carry the protection key of now: nothing is issued', () => {
    expect(pqWordsView(state({ kept: true }))).toBe('kept');
    // Kept before the status of the words is read: still kept, the issue is never offered.
    expect(pqWordsView(state({ kept: true, status: null }))).toBe('kept');
  });

  it('offers the form for words issued before the protection, and for none at all', () => {
    expect(pqWordsView(state({}))).toBe('form');
    expect(pqWordsView(state({ status: none }))).toBe('form');
  });

  it('keeps the card while words are shown, whatever the status says meanwhile', () => {
    expect(pqWordsView(state({ shown: true }))).toBe('card');
    expect(pqWordsView(state({ shown: true, kept: true }))).toBe('card');
  });

  it('offers no new words once words were confirmed here, while the status of the messenger catches up', () => {
    expect(pqWordsView(state({ confirmed: true }))).toBe('kept');
  });

  it('waits for the status, and says when it could not be read', () => {
    expect(pqWordsView(state({ status: null }))).toBe('loading');
    expect(pqWordsView(state({ status: null, failed: true }))).toBe('failed');
  });

  // F18b of the second QA of 2026-12-10: after a right check of the three words the card stayed for the seconds of the
  // confirmation with its «Done», beside the «Done» of the screen once the status said the words were kept.
  it('takes the card away the moment the three words are checked, and says they are being put in force until it ends', () => {
    expect(pqWordsView(state({ shown: true, saving: true }))).toBe('saving');
    // The status of the messenger says they carry the key before the confirmation ended: still being put in force.
    expect(pqWordsView(state({ shown: true, saving: true, kept: true }))).toBe('saving');
    // Ended: kept; refused, the card with its words comes back.
    expect(pqWordsView(state({ confirmed: true, saving: false }))).toBe('kept');
    expect(pqWordsView(state({ shown: true, saving: false }))).toBe('card');
  });
});

describe('which words are issued', () => {
  it('issues anew words issued here, and the first ones where none are', () => {
    expect(pqWordsWhat(old)).toBe('reissue');
    expect(pqWordsWhat(none)).toBe('setup');
    expect(pqWordsWhat(null)).toBe('setup');
  });
});

describe('what the form of the words says', () => {
  it('says why new words, and that the old ones work until the new ones are confirmed', () => {
    const f = pqWordsForm(old, 'joined', false, NOW);
    expect(f.lines).toEqual([
      { key: 'cloud_escrow_withheld_note', tone: 'info' },
      { key: 'cloud_recovery_reissue_hint', tone: 'warn' },
    ]);
    expect(f.button).toBe('cloud_recovery_reissue');
    expect(f.secret).toBe(true);
  });

  it('leaves the why to the screen of the messenger for words the trusted people hold parts of', () => {
    for (const withheld of ['shares', 'shares_unknown', 'answers', 'set_before_protection']) {
      expect(keys(pqWordsForm(status({ ...old, escrow_pq_withheld: withheld }), 'joined', false, NOW))).toEqual(['cloud_recovery_reissue_hint']);
    }
  });

  // Rows 276, 277: new words would leave to the trusted people without the key again — no button, only why.
  it('offers no new words that would carry no protection key either', () => {
    const f = pqWordsForm(status({ ...old, escrow_pq_withheld: 'shares', new_words_withheld: 'shares' }), 'joined', false, NOW);
    expect(f).toEqual({ lines: [{ key: 'cloud_escrow_withheld_steps_note', tone: 'info' }], after: [], button: null, secret: false, accept: false });
    expect(pqWordsForm(status({ ...old, escrow_pq_withheld: 'shares', new_words_withheld: null }), 'joined', false, NOW).button).toBe('cloud_recovery_reissue');
  });

  it('shows the first words, and turns on the vault of Veydan Cloud where the device syncs nowhere', () => {
    expect(pqWordsForm(none, 'joined', false, NOW)).toEqual({ lines: [], after: [], button: 'cloud_recovery_show_words', secret: true, accept: false });
    expect(pqWordsForm(none, 'none', false, NOW).lines).toEqual([{ key: 'cloud_recovery_turns_sync_on', tone: 'info' }]);
  });

  it('offers no button while a storage of the person\'s own is not connected: the key backup is the way on this screen', () => {
    expect(pqWordsForm(none, 'own', false, NOW)).toEqual({ lines: [{ key: 'cloud_recovery_no_vault', tone: 'warn' }], after: [], button: null, secret: false, accept: false });
  });

  // QA 2026-12-10, D2: a 5.2 phone with a lock, never bound to sync, whose account has a vault. The join the words need
  // is refused by its lock: said before anything is typed, no field of the secret, no button — the key backup below.
  it('says up front that a lock refusing the join of the vault keeps the words off this device', () => {
    const f = pqWordsForm(none, 'none', false, NOW, { lockBlocks: true });
    expect(f).toEqual({ lines: [{ key: 'cloud_pq_words_lock', tone: 'warn' }], after: [], button: null, secret: false, accept: false });
    // A refusal of before is not offered past it either.
    expect(pqWordsForm(none, 'none', true, NOW, { lockBlocks: true }).button).toBeNull();
    // Words issued here, or waiting, need no join: the lock says nothing of them.
    expect(pqWordsForm(old, 'none', false, NOW, { lockBlocks: true }).button).toBe('cloud_recovery_reissue');
  });

  // QA 2026-12-10, D1: the vault of the account opens only the old way. Said calmly, with what makes it the person's
  // own (the protection turned on a moment ago), and the button joins it on their word — no alarm, no dead end.
  it('asks the person whether a vault still locked the old way is theirs, and joins it on their word', () => {
    const f = pqWordsForm(none, 'none', false, NOW, { downgraded: true });
    expect(f.lines).toEqual([
      { key: 'cloud_w_vault_downgraded', tone: 'info' },
      { key: 'settings_sync_accept_v1_hint', tone: 'info' },
    ]);
    expect(f.lines.some((l) => l.tone === 'danger')).toBe(false);
    expect(f.button).toBe('settings_sync_accept_v1');
    expect(f.accept).toBe(true);
    expect(f.secret).toBe(true);
  });

  it('offers the words that wait for the confirmation once more', () => {
    const f = pqWordsForm(status({ ...old, words_prepared: true, words_token: 'ab' }), 'joined', false, NOW);
    expect(f.lines).toEqual([{ key: 'cloud_recovery_words_wait', tone: 'info' }]);
    expect(f.button).toBe('cloud_recovery_show_words');
  });

  it('says how confirmed words stand that are not in force yet, as the page «Account» does', () => {
    const putting = status({ ...old, words_prepared: true, words_confirmed: true, words_confirmed_stuck: 'shares_not_acked', words_confirmed_stuck_since: NOW - 60 });
    expect(pqWordsForm(putting, 'joined', false, NOW).lines).toEqual([{ key: 'cloud_recovery_pending', tone: 'info' }]);
    // The protection of this device waits for the servers: a try fails with the same code, the button is shut by the form.
    const unsettled = status({ ...old, words_prepared: true, words_confirmed: true, words_confirmed_stuck: 'pq_unsettled', words_confirmed_stuck_since: NOW - 2 * WAITS_BY_ITSELF_SECS });
    expect(pqWordsForm(unsettled, 'joined', false, NOW).lines).toEqual([{ key: 'cloud_recovery_words_unsettled', tone: 'warn' }]);
  });

  it('offers «Issue anew» where only that helps: a refusal «issued on another device», or confirmed words that cannot go in force beside another device\'s', () => {
    const refused = pqWordsForm(none, 'joined', true, NOW);
    // Under the refusal itself, as the first start says it.
    expect(refused.lines).toEqual([]);
    expect(refused.after).toEqual([{ key: 'cloud_recovery_elsewhere_hint', tone: 'warn' }]);
    expect(refused.button).toBe('cloud_recovery_elsewhere_anew');
    const full = status({ ...old, words_prepared: true, words_confirmed: true, words_confirmed_stuck: 'escrow_full' });
    const f = pqWordsForm(full, 'joined', false, NOW);
    expect(f.lines.map((l) => l.tone)).toEqual(['danger']);
    expect(f.after).toEqual([]);
    expect(f.button).toBe('cloud_recovery_elsewhere_anew');
    expect(f.secret).toBe(true);
  });
});
