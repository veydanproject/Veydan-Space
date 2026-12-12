// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { CloudRecoveryKeyStatus } from '$lib/cloud/api';
import { accessWordKey, escrowNotes, forcesReissue, lockWordsLine, needsReissueFirst } from '$lib/cloud/accessWords';
import { recoveryRefusal } from '$lib/cloud/recoveryKey';

const status = (over: Partial<CloudRecoveryKeyStatus> = {}): CloudRecoveryKeyStatus => ({
  issued: true, generation: 1, escrow_written_at: 1, lock_recovery_version: 2, words_prepared: false, words_confirmed: false, ...over,
});

describe('do the words open the lock of this device', () => {
  it('says nothing without a lock or from an older backend', () => {
    expect(lockWordsLine(status())).toBeNull();
    expect(lockWordsLine(status({ lock_words: 'no_lock' }))).toBeNull();
    expect(lockWordsLine(null)).toBeNull();
  });

  it('says that they do, and that another set is in the lock and leads to a reissue', () => {
    expect(lockWordsLine(status({ lock_words: 'under' }))).toMatchObject({ key: 'cloud_lockw_under', reissue: false });
    expect(lockWordsLine(status({ lock_words: 'other' }))).toMatchObject({ key: 'cloud_lockw_other', reissue: true });
    expect(lockWordsLine(status({ lock_words: 'unknown' }))?.reissue).toBe(false);
  });

  it('says what the app waits for while no words open the lock yet', () => {
    const waits = { no_key_here: 'cloud_lockw_no_key', words_wait: 'cloud_lockw_words_wait', not_confirmed: 'cloud_lockw_not_confirmed', offline: 'cloud_lockw_offline' } as const;
    for (const [wait, key] of Object.entries(waits)) {
      expect(lockWordsLine(status({ lock_words: 'none', lock_words_wait: wait as keyof typeof waits }))?.key).toBe(key);
    }
    expect(lockWordsLine(status({ lock_words: 'none' }))?.key).toBe('cloud_lockw_none');
  });

  // Row 168: two sets of words stand for the account; the way out is new words, never «confirm this device».
  it('leads to new words when another set of words is kept beside these, and only then', () => {
    expect(lockWordsLine(status({ lock_words: 'none', lock_words_wait: 'other_escrow' }))).toEqual({ key: 'cloud_lockw_other_escrow', tone: 'warn', reissue: true });
    expect(lockWordsLine(status({ lock_words: 'none', lock_words_wait: 'not_confirmed' }))?.reissue).toBe(false);
  });
});

describe('the copy under the words', () => {
  it('notes an escrow nothing reads, and one open to the shares, with the reissue as the way on', () => {
    expect(escrowNotes(status({ escrow_unreadable: true }))).toEqual([{ key: 'cloud_escrow_unreadable_note', tone: 'warn', reissue: true }]);
    expect(escrowNotes(status({ escrow_exposed_to_shares: true }))[0].key).toBe('cloud_escrow_exposed_note');
  });

  // Row 97: words issued «for the trusted people» whose people were never set up keep the protection out (`shares`):
  // the note says so and offers the plain reissue, whose words carry it again.
  it('notes words made for trusted people that carry no protection, with the reissue', () => {
    expect(escrowNotes(status({ escrow_pq_withheld: 'shares' }))).toEqual([{ key: 'cloud_escrow_withheld_note', tone: 'info', reissue: true }]);
  });

  // Rows 276, 277, 281 (the live check of 2026-12-12): new words would leave classically to the same trusted people,
  // so the note says why and where the way is, and asks for no new words.
  it('sends to no new words where they would carry no protection either', () => {
    const steps = { key: 'cloud_escrow_withheld_steps_note', tone: 'info', reissue: false };
    expect(escrowNotes(status({ escrow_pq_withheld: 'shares', new_words_withheld: 'shares' }))).toEqual([steps]);
    expect(escrowNotes(status({ escrow_pq_withheld: 'answers', new_words_withheld: 'shares' }))).toEqual([steps]);
    // Turned off (step 1 of the steps): new words carry it again, and the note leads to them.
    expect(escrowNotes(status({ escrow_pq_withheld: 'shares', new_words_withheld: null }))[0].key).toBe('cloud_escrow_withheld_note');
    // Words that carry the protection: nothing to say.
    expect(escrowNotes(status({ new_words_withheld: 'shares' }))).toEqual([]);
  });

  it('notes words that carry no secret (issued before shares were counted), once', () => {
    expect(escrowNotes(status({ escrow_pq_withheld: 'shares_unknown' }))[0].key).toBe('cloud_escrow_withheld_note');
    expect(escrowNotes(status({ escrow_pq_withheld: 'shares_unknown', escrow_exposed_to_shares: true })).map((n) => n.key)).toEqual(['cloud_escrow_exposed_note']);
  });

  it('notes words kept by answers and a write that is refused', () => {
    expect(escrowNotes(status({ escrow_pq_withheld: 'answers' })).map((n) => n.key)).toEqual(['cloud_escrow_answers_note']);
    expect(escrowNotes(status({ escrow_blocked: true })).map((n) => n.key)).toEqual(['cloud_escrow_blocked_note']);
  });

  it('holds the trusted people at new words only where no set stands', () => {
    expect(forcesReissue(status({ shares_need_reissue: true }), false)).toBe(true);
    expect(forcesReissue(status({ shares_need_reissue: true }), true)).toBe(false);
    expect(forcesReissue(status(), false)).toBe(false);
  });

  it('is silent for healthy words, for words not issued, and for the need of a reissue before people (not an alarm)', () => {
    expect(escrowNotes(status())).toEqual([]);
    expect(escrowNotes(status({ issued: false, escrow_unreadable: true }))).toEqual([]);
    expect(escrowNotes(status({ shares_need_reissue: true }))).toEqual([]);
  });
});

describe('new words before the trusted people (D25)', () => {
  it('is asked by the status, or by a refused setup', () => {
    expect(needsReissueFirst(status({ shares_need_reissue: true }), null)).toBe(true);
    expect(needsReissueFirst(status(), { code: 'recovery_reissue_first', message: '', request_id: null })).toBe(true);
    expect(needsReissueFirst(status(), null)).toBe(false);
    expect(needsReissueFirst(null, null)).toBe(false);
  });
});

describe('the refusals of the words and the escrow', () => {
  it('have a sentence each and never show the code', () => {
    const tr = (key: string) => key;
    for (const code of ['recovery_reissue_first', 'pq_needs_confirm', 'pq_unsettled', 'escrow_newer', 'escrow_unreadable', 'escrow_other_account', 'escrow_no_secret']) {
      expect(accessWordKey(code), code).not.toBeNull();
      // The words flow words `pq_unsettled` for itself (recoveryKey.test.ts); the rest read the same here.
      if (code !== 'pq_unsettled') expect(recoveryRefusal({ code, message: '', request_id: null }, tr)).toBe(accessWordKey(code));
    }
    expect(recoveryRefusal({ code: 'vault_unreachable', message: '', request_id: null }, tr)).toBe('cloud_w_vault_unreachable');
    expect(recoveryRefusal({ code: 'brand_new', message: '', request_id: null }, tr)).toBe('cloud_w_unknown');
  });
});
