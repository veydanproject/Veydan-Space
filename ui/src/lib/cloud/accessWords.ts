// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the card of the words and the trusted people say of the state of the 12 words of the account
// (cloud-recovery.md §4, §8.7; pq-plan §11 rows 24, 44, 52, 64, 97, 100, 165, 168): whether they open the lock of this
// device, what stands in the escrow, and when new words are needed before people are set up (D25).

import type { TranslationKey } from '$lib/core/i18n';
import type { CloudError, CloudRecoveryKeyStatus } from '$lib/cloud/api';

/** What the words say of the lock of this device, or null when there is nothing to say. */
export interface LockWordsLine {
  key: TranslationKey;
  tone: 'ok' | 'warn' | 'info';
  /** `other` leads to new words: the existing reissue, the button of the row (the note carries none of its own, row 281). */
  reissue: boolean;
}

/**
 * `lock_words` and `lock_words_wait` of `cloud_recovery_status` as one line. `no_lock` and a status of an older
 * backend say nothing. `none` says that the words do not open the lock yet, and what the app waits for.
 */
export function lockWordsLine(s: CloudRecoveryKeyStatus | null): LockWordsLine | null {
  if (!s?.lock_words) return null;
  switch (s.lock_words) {
    case 'no_lock':
      return null;
    case 'under':
      return { key: 'cloud_lockw_under', tone: 'ok', reissue: false };
    case 'other':
      return { key: 'cloud_lockw_other', tone: 'warn', reissue: true };
    case 'unknown':
      return { key: 'cloud_lockw_unknown', tone: 'info', reissue: false };
    case 'none':
      switch (s.lock_words_wait) {
        case 'no_key_here':
          return { key: 'cloud_lockw_no_key', tone: 'warn', reissue: false };
        case 'words_wait':
          return { key: 'cloud_lockw_words_wait', tone: 'info', reissue: false };
        case 'not_confirmed':
          return { key: 'cloud_lockw_not_confirmed', tone: 'info', reissue: false };
        // Two sets of words stand for the account: only new words make one set, and the lock gets their wrap (row 168).
        case 'other_escrow':
          return { key: 'cloud_lockw_other_escrow', tone: 'warn', reissue: true };
        case 'offline':
          return { key: 'cloud_lockw_offline', tone: 'info', reissue: false };
        default:
          return { key: 'cloud_lockw_none', tone: 'warn', reissue: false };
      }
    default:
      return null;
  }
}

/** A thing the state of the escrow asks the person to look at. */
export interface EscrowNote {
  key: TranslationKey;
  tone: 'warn' | 'info';
  /** New words are the way on (the existing reissue, the button of the row: the note carries none of its own, row 281). */
  reissue: boolean;
}

/**
 * The state of the copy under the 12 words, in words. It never alarms by itself: it is a note on the card of
 * the words, with the reissue as the way on. `shares_need_reissue` is not here: it is shown on entering the
 * settings of the trusted people only (`needsReissueFirst`).
 */
export function escrowNotes(s: CloudRecoveryKeyStatus | null): EscrowNote[] {
  if (!s || !s.issued) return [];
  const notes: EscrowNote[] = [];
  if (s.escrow_unreadable) notes.push({ key: 'cloud_escrow_unreadable_note', tone: 'warn', reissue: true });
  if (s.escrow_exposed_to_shares) notes.push({ key: 'cloud_escrow_exposed_note', tone: 'warn', reissue: true });
  // New words would carry no secret either: the trusted people in place would get their parts without it again. The note
  // says why and where the way is (the key backup, the steps of the vault), never «issue new words» (rows 276, 277, 281).
  const ahead: EscrowNote = { key: 'cloud_escrow_withheld_steps_note', tone: 'info', reissue: false };
  const stuck = s.new_words_withheld === 'shares';
  // Words issued before shares were counted, or whose shares went out without the post-quantum seal: the escrow
  // carries no secret, so these words do not restore the protection (rows 44, 52, 64).
  if (!s.escrow_exposed_to_shares && (s.escrow_pq_withheld === 'shares' || s.escrow_pq_withheld === 'shares_unknown')) {
    notes.push(stuck ? ahead : { key: 'cloud_escrow_withheld_note', tone: 'info', reissue: true });
  }
  // Answers to questions do not restore the protection either; a write the server refuses is said, not hidden.
  if (s.escrow_pq_withheld === 'answers') notes.push(stuck ? ahead : { key: 'cloud_escrow_answers_note', tone: 'info', reissue: true });
  if (s.escrow_blocked) notes.push({ key: 'cloud_escrow_blocked_note', tone: 'warn', reissue: false });
  return notes;
}

/**
 * Whether the settings of the trusted people open on the step «issue new words first» (D25): the status says
 * the shares need it, or the setup was refused with `recovery_reissue_first`.
 */
export function needsReissueFirst(s: CloudRecoveryKeyStatus | null, error: CloudError | null): boolean {
  return s?.shares_need_reissue === true || error?.code === 'recovery_reissue_first';
}

/**
 * Whether entering the settings of the trusted people is held at the step «new words first»: only where no set
 * stands yet (the picker of a first set). A set that stands (5б: a fully hybrid set under words that once carried the
 * secret is allowed) keeps its list, Check, Replace and Turn off, and gets a quiet offer instead.
 */
export function forcesReissue(s: CloudRecoveryKeyStatus | null, configured: boolean): boolean {
  return needsReissueFirst(s, null) && !configured;
}

/** Where the flow «new words for the trusted people» stands. */
export type ReissueStep = 'explain' | 'words' | 'done';

/** The sentence of a refusal of the codes of the escrow and the words (cloud-recovery.md §4, §6, §8.7). */
export function accessWordKey(code: string): TranslationKey | null {
  switch (code) {
    case 'recovery_reissue_first':
      return 'cloud_w_recovery_reissue_first';
    case 'pq_needs_confirm':
      return 'cloud_w_pq_needs_confirm';
    case 'pq_unsettled':
      return 'cloud_w_pq_unsettled';
    case 'escrow_newer':
      return 'cloud_w_escrow_newer';
    case 'escrow_unreadable':
      return 'cloud_w_escrow_unreadable';
    case 'escrow_other_account':
      return 'cloud_w_escrow_other_account';
    case 'escrow_no_secret':
      return 'cloud_w_escrow_no_secret';
    default:
      return null;
  }
}
