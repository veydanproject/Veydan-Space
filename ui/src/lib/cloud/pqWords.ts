// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The 12 words on the mandatory screen of the post-quantum protection (internal/pq-plan.md D30, row 213): where they
// stand and what the form says, from what the messenger says of the words of now (`kept`) and from the status of the
// Recovery Key (`cloud_recovery_status`). Pure, so that the rules are tested apart from the page (PqWords.svelte).

import type { TranslationKey } from '$lib/core/i18n';
import type { CloudRecoveryKeyStatus } from '$lib/cloud/api';
import { confirmedWay, peopleSilent, waitingLine, wordsFinal } from '$lib/cloud/recoveryKey';
import type { VaultState } from '$lib/cloud/vault';

/**
 * What the words of the screen show: the card of words being written down (`card`), words checked and being put in force
 * (`saving`), words that carry the protection key of now (`kept`: nothing is issued), the status being read (`loading`)
 * or not read (`failed`), or the form that issues them.
 */
export type PqWordsView = 'card' | 'saving' | 'kept' | 'loading' | 'failed' | 'form';

export interface PqWordsState {
  /** The messenger says the words in force carry the protection key of now. */
  kept: boolean;
  /** Words were confirmed here, on this screen: none are offered again while the status catches up. */
  confirmed: boolean;
  /** Words are on the card. */
  shown: boolean;
  /**
   * The three words were checked and the words are being put in force (`cloud_recovery_key_confirm`, seconds: the
   * escrow written, the old words retired, the lock wrapped anew).
   */
  saving?: boolean;
  status: CloudRecoveryKeyStatus | null;
  /** The status could not be read. */
  failed: boolean;
}

/**
 * Words on the card come first: a status read meanwhile never hides them. Checked, they leave the card at once and the
 * screen says they are being put in force until that ends (F18b of the second QA of 2026-12-10: the card stood there
 * with its «Done» for the seconds of the confirmation, and beside the «Done» of the screen once the status caught up).
 */
export function pqWordsView(s: PqWordsState): PqWordsView {
  if (s.saving) return 'saving';
  if (s.shown) return 'card';
  if (s.kept || s.confirmed) return 'kept';
  if (!s.status) return s.failed ? 'failed' : 'loading';
  return 'form';
}

/**
 * Words issued on this device that do not carry the protection key are issued anew (`reissue`: the old ones work until
 * the new ones are confirmed); none issued here: the first ones (`setup`), which the storage refuses as «issued on
 * another device» where another device has them, and the form then offers «Issue anew».
 */
export function pqWordsWhat(status: CloudRecoveryKeyStatus | null): 'setup' | 'reissue' {
  return status?.issued ? 'reissue' : 'setup';
}

/** A line of the form. */
export interface PqWordsLine {
  key: TranslationKey;
  tone: 'info' | 'warn' | 'danger';
}

/** What a first setup here found of the vault of the account (`WordsFlow`): the join it needs, and how it stands. */
export interface PqWordsJoin {
  /** The lock of this device refuses the join of the vault the account has: the words are not made here. */
  lockBlocks?: boolean;
  /** The vault refused the join as one locked the old way only, and the person may say it is theirs. */
  downgraded?: boolean;
}

/** What the form says and its button (`null`: none, the storage of the person's own is to be connected first). */
export interface PqWordsForm {
  lines: PqWordsLine[];
  /** Said under the refusal, after it: what «Issue anew» does to the words of the other device. */
  after: PqWordsLine[];
  button: TranslationKey | null;
  /** The secret of the lock is asked (when one is on). */
  secret: boolean;
  /** The button says «it is my vault»: the join with the person's word (`WordsFlow.accept`), then the words. */
  accept: boolean;
}

/**
 * The form of the words, as the page «Account» and the first start say it. Words confirmed and not in force yet: how
 * they stand (`waitingLine`), the button shows them once more («Issue anew» where only that helps). Words shown and not
 * confirmed: they wait. A reissue: why new words (the words of now restore the account but not the protection; words
 * the trusted people hold parts of are said by the screen of the messenger itself, `msg_pq_words_withheld`) and that
 * the old words work until the new ones are confirmed; none where new words would carry no key either
 * (`new_words_withheld`: the trusted people would get their parts without it again, rows 276, 277), only why. A first setup: the vault of sync it turns on, or the storage of
 * the person's own to connect first (then no button: the key backup is the way on this screen). A first setup that
 * would join the vault of the account (QA 2026-12-10, D1, D2): a lock on this device that refuses the join is said
 * first, with no field and no button (the key backup is the way); a vault still locked the old way is said calmly,
 * as the protection turned on a moment ago explains it, and the button joins it on the person's word. A refusal
 * «issued on another device»: «Issue anew», and what it does to the words of the other device.
 */
export function pqWordsForm(
  status: CloudRecoveryKeyStatus | null,
  vault: VaultState,
  anew: boolean,
  now: number,
  join: PqWordsJoin = {},
): PqWordsForm {
  const way = confirmedWay(status, now);
  const what = pqWordsWhat(status);
  const lines: PqWordsLine[] = [];
  const after: PqWordsLine[] = [];
  let button: TranslationKey | null = 'cloud_recovery_show_words';
  if (way) {
    lines.push({
      key: waitingLine(way, wordsFinal(status), peopleSilent(status), status?.words_confirmed_stuck ?? null),
      tone: way === 'wait' ? 'info' : way === 'unsettled' ? 'warn' : 'danger',
    });
  } else if (status?.words_prepared) {
    lines.push({ key: waitingLine(null), tone: 'info' });
  } else if (what === 'reissue' && status?.new_words_withheld === 'shares') {
    // New words would carry no protection key either (rows 276, 277): why, and no button — the screen's key backup is the way.
    lines.push({ key: 'cloud_escrow_withheld_steps_note', tone: 'info' });
    return { lines, after, button: null, secret: false, accept: false };
  } else if (what === 'reissue') {
    if (!status?.escrow_pq_withheld) lines.push({ key: 'cloud_escrow_withheld_note', tone: 'info' });
    lines.push({ key: 'cloud_recovery_reissue_hint', tone: 'warn' });
    button = 'cloud_recovery_reissue';
  } else if (join.lockBlocks) {
    lines.push({ key: 'cloud_pq_words_lock', tone: 'warn' });
    return { lines, after, button: null, secret: false, accept: false };
  } else if (join.downgraded) {
    lines.push({ key: 'cloud_w_vault_downgraded', tone: 'info' }, { key: 'settings_sync_accept_v1_hint', tone: 'info' });
    return { lines, after, button: 'settings_sync_accept_v1', secret: true, accept: true };
  } else if (vault === 'none') {
    lines.push({ key: 'cloud_recovery_turns_sync_on', tone: 'info' });
  } else if (vault === 'own') {
    lines.push({ key: 'cloud_recovery_no_vault', tone: 'warn' });
    button = null;
  }
  if (anew || way === 'anew') {
    if (anew) after.push({ key: 'cloud_recovery_elsewhere_hint', tone: 'warn' });
    button = 'cloud_recovery_elsewhere_anew';
  }
  return { lines, after, button, secret: button !== null, accept: false };
}
