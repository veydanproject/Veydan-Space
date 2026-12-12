// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The words the Recovery Key is refused with (cloud-recovery.md §6), the
// same on the page «Account» and in the step of the first start.

import type { TranslationKey } from '$lib/core/i18n';
import { accessWordKey } from '$lib/cloud/accessWords';
import { sentenceKey } from '$lib/cloud/vaultWords';
import { SWITCHING, whileSwitching } from '$lib/core/sync/accountSwitch';
import { asCloudError, cloudApi, type CloudError, type CloudRecoveryInfo, type CloudRecoveryKeyIssued, type CloudRecoveryKeyStatus } from '$lib/cloud/api';

/**
 * A refusal only the person's word to issue anew gets past: the key lives on another device
 * (`issued_elsewhere`: the storage holds a copy this device knows nothing of, or the words of this
 * device were replaced), or the storage holds two copies of the account already (`escrow_full`).
 */
export function asksAnew(e: CloudError): boolean {
  return e.code === 'issued_elsewhere' || e.code === 'escrow_full';
}

/** The words were shown, or the call was refused and «Issue anew» is to be offered. */
export type IssueResult = { shown: CloudRecoveryKeyIssued } | { anew: CloudError };

/**
 * One try to issue the words, on the page «Account» and in the first start alike. A call that was
 * not sent `anyway` and is refused with a word of `asksAnew` answers `anew`: the form then says
 * so, offers «Issue anew», and the next try is sent `anyway`. Any other refusal is thrown, and so
 * is one of a call that carried the person's word already.
 *
 * `again`: the call shows words that wait once more (`wordsAgain` of the status the row was drawn from). It is
 * refused with `reissue_not_prepared` when they wait no more: the row was behind, and the status is read again.
 *
 * Another key signed in here and the sync of the device is still moving to the vault of its account: the words
 * would name the vault of the account before, so the call waits for the sync and is made again (platform-spec 9.9).
 */
export async function issueWords(what: 'setup' | 'reissue', current: string | null, anyway: boolean, again: string | null = null): Promise<IssueResult> {
  try {
    const shown = await whileSwitching(() => (what === 'setup' ? cloudApi.recoveryKeyShowOnce(current, anyway, again) : cloudApi.recoveryKeyReissue(current, anyway, again)));
    return { shown };
  } catch (e) {
    const refusal = asCloudError(e);
    if (!anyway && asksAnew(refusal)) return { anew: refusal };
    throw e;
  }
}

/** The token of the words the row offers to show once more (they wait, or are confirmed and not in force yet); `null` when the row offers none. */
export function wordsAgain(status: CloudRecoveryKeyStatus | null): string | null {
  return status?.words_prepared ? (status.words_token ?? null) : null;
}

/**
 * The row of the key says «issued on another device» before any call: nothing of the key is on
 * this device while vcloud says the recovery is configured (KA1-02), or another device of the
 * account says in its card that it wrote the words (`words_elsewhere`, F2 of the QA of
 * 2026-12-10), or the device learnt that its words were replaced elsewhere.
 */
export function keyElsewhere(status: CloudRecoveryKeyStatus | null, recovery: CloudRecoveryInfo | null): boolean {
  if (!status) return false;
  return (!status.issued && (recovery?.configured === true || status.words_elsewhere === true)) || status.replaced_elsewhere === true;
}

/**
 * How words the person confirmed stand while they are not in force yet (`words_confirmed_stuck` of the status):
 * `wait` — the app finishes by itself; `retry` — it needs the person: the words are shown again (the secret of the
 * lock is asked) and confirmed once more; `anew` — these words cannot be put in force beside what the storage
 * holds of another device: they are given up and the words issued anew; `unsettled` — the protection of this device
 * has waited for the servers to confirm its key for more than a day: a try of the person fails with the same code, so none
 * is offered, only cancel.
 */
export type ConfirmedWay = 'wait' | 'retry' | 'anew' | 'unsettled';

/**
 * What a confirmation carried on by the app gets past by itself: the trusted people have not answered yet, the
 * network, the storage, a server that is busy or failed, a clock that was off, a closed lock, a secret of this
 * device whose record has not come back from the relays yet.
 */
/** The account has not settled on the protection key of this device (the code the words flow is refused with while it waits). */
const UNSETTLED = 'pq_unsettled';

const PASSES_BY_ITSELF = new Set([
  'shares_not_acked',
  'transport',
  'offline',
  'no_host',
  'no_relay',
  'storage',
  'internal',
  'busy',
  'auth_expired',
  'rate_limited',
  'locked',
  'messenger_stopped',
  'escrow_not_stored',
  'escrow_changed',
  'pq_unsettled',
]);

/**
 * For how long «it finishes by itself» is believed, seconds: a day. Past it the same code is a thing for the
 * person to look at — fewer of the trusted people may be left than the shares need, a server may be gone for good.
 */
export const WAITS_BY_ITSELF_SECS = 24 * 60 * 60;

/**
 * The trusted people have not answered the confirmed words for a day or more: the first try that ended for want of
 * their acks and the latest one are that far apart (`words_confirmed_people_since`, `…_last`). Counted by those two
 * alone — a start without the network in between restarts nothing —, and only while the confirmation waits with a
 * code that passes by itself: what needs the person's own step (the secret of the lock) is said first. Never after
 * the replace: the shares went before it.
 */
export function peopleSilent(status: CloudRecoveryKeyStatus | null): boolean {
  if (!status?.words_confirmed || wordsFinal(status)) return false;
  const stuck = status.words_confirmed_stuck;
  if (!stuck || !PASSES_BY_ITSELF.has(stuck)) return false;
  const since = status.words_confirmed_people_since;
  const last = status.words_confirmed_people_last;
  return typeof since === 'number' && typeof last === 'number' && last - since >= WAITS_BY_ITSELF_SECS;
}

/** The confirmed words took the place of the others in the storage (or may have): nothing is cancelled or issued anew from here, only the lock is left. */
export function wordsFinal(status: CloudRecoveryKeyStatus | null): boolean {
  return status?.words_confirmed === true && status.words_final === true;
}

/**
 * The way of words confirmed and not in force; `null` when none are. `now`: unix seconds. A code nobody named
 * here needs the person, and so does one that «finishes by itself» for longer than a day: the row then says how
 * the words stand — never «it finishes by itself» of something that may not. After the replace (`wordsFinal`)
 * nothing is given up: never `anew`.
 */
export function confirmedWay(status: CloudRecoveryKeyStatus | null, now: number): ConfirmedWay | null {
  if (!status?.words_confirmed) return null;
  const stuck = status.words_confirmed_stuck;
  if (!stuck) return 'wait';
  // Waiting for the key of this device to be confirmed: a retry (the secret of the lock) fails with the same code, so past a
  // day the row says it still waits for the protection, and offers cancel only.
  if (stuck === UNSETTLED && !wordsFinal(status)) {
    const since = status.words_confirmed_stuck_since;
    return typeof since === 'number' && now - since > WAITS_BY_ITSELF_SECS ? 'unsettled' : 'wait';
  }
  if (PASSES_BY_ITSELF.has(stuck)) {
    if (peopleSilent(status)) return 'retry';
    // The wait for the people is counted by their own two times (`peopleSilent`), never by the age of the code.
    // Asked within a day, they may still answer; asked last more than a day ago, no try of the app reaches them
    // (it ends on the network each time), and the person's own try does: the row says so.
    const last = status.words_confirmed_people_last;
    if (typeof last === 'number') {
      if (now - last > WAITS_BY_ITSELF_SECS) return 'retry';
      if (stuck === 'shares_not_acked') return 'wait';
    }
    const since = status.words_confirmed_stuck_since;
    return typeof since === 'number' && now - since > WAITS_BY_ITSELF_SECS ? 'retry' : 'wait';
  }
  if (wordsFinal(status)) return 'retry';
  return stuck === 'escrow_full' || stuck === 'issued_elsewhere' ? 'anew' : 'retry';
}

/**
 * What the row of words that are not in force yet says: they wait for the person's «Done», are being put in
 * place, or are stuck. Stuck before the replace, the old words still open the account and the row says so; after
 * it (`final`) they may not, and the row says that instead. Stuck on the trusted people (`people`:
 * `peopleSilent` of the status — they have not answered for a day), neither «try again» nor new words help while
 * they do not answer: the row names the way that does — the trusted people are turned off, or the words cancelled.
 */
export function waitingLine(way: ConfirmedWay | null, final = false, people = false, stuck: string | null = null): TranslationKey {
  if (way === null) return 'cloud_recovery_words_wait';
  if (way === 'unsettled' || (way === 'wait' && stuck === UNSETTLED)) return 'cloud_recovery_words_unsettled';
  if (way === 'wait') return 'cloud_recovery_pending';
  if (final) return 'cloud_recovery_words_final';
  return people ? 'cloud_recovery_words_people' : 'cloud_recovery_words_stuck';
}

/**
 * What the row of confirmed words offers: cancel unless the replace happened (`final`); «issue anew» for `anew`; the
 * words once more (with the secret of the lock) unless that would fail with the same code (`unsettled`) or give them up (`anew`).
 */
export function wordsActions(way: ConfirmedWay | null, final: boolean): { cancel: boolean; anew: boolean; show: boolean; secret: boolean } {
  return { cancel: !final, anew: way === 'anew', show: way !== 'anew' && way !== 'unsettled', secret: way !== 'anew' && way !== 'unsettled' };
}

/** What is said of the words in force on this device: the key, and the date they were issued here when they were. */
export interface WordsHereLine {
  key: 'cloud_recovery_issued' | 'cloud_recovery_restored_here' | 'cloud_recovery_in_force';
  date: number | null;
}

/**
 * What the last step of the first start and the screen of the protection say of the words in force on this device
 * (N3 of the second QA of 2026-12-10): when they were issued here, the date; on a device a restore by the 12 words
 * brought the account to in this run, that it was restored by the words in force and they stay valid; else that the
 * words in force are here and stay valid. Never «issued on this device», which words read here were not. Words of this
 * device replaced on another one (`replaced_elsewhere`) are not the words in force: neither their date nor the restore by
 * them is said, only that the words in force stay valid — the screen of the protection counts them by the card of the
 * device that issued them (№3 of the review of 2026-12-12, the review of the seams).
 */
export function wordsHereLine(status: CloudRecoveryKeyStatus | null, restoredHere: boolean): WordsHereLine {
  if (status?.replaced_elsewhere) return { key: 'cloud_recovery_in_force', date: null };
  if (status?.words_issued_at) return { key: 'cloud_recovery_issued', date: status.words_issued_at };
  return { key: restoredHere ? 'cloud_recovery_restored_here' : 'cloud_recovery_in_force', date: null };
}

/** The words of a refusal of the module, by its code (cloud-api.md §12). */
export function recoveryRefusal(e: CloudError, tr: (key: TranslationKey) => string): string {
  switch (e.code) {
    case 'wrong_password':
      return tr('cloud_recovery_wrong_password');
    case 'already_set_up':
      return tr('cloud_recovery_already');
    case 'issued_elsewhere':
    case 'escrow_full':
      return tr('cloud_recovery_elsewhere');
    case 'reissue_pending':
      return tr('cloud_recovery_pending');
    // What Rust lets pass by itself in this flow: each has its own sentence (`storage` here is the storage service, not the PIN).
    case 'offline':
    case 'no_relay':
      return tr('cloud_err_no_host');
    case 'storage':
      return tr('cloud_w_words_storage');
    case 'busy':
    case 'internal':
      return tr('cloud_w_words_busy');
    case 'shares_not_acked':
      return tr('cloud_w_shares_not_acked');
    case 'escrow_not_stored':
      return tr('cloud_w_escrow_not_stored');
    case 'escrow_changed':
      return tr('cloud_w_escrow_changed');
    case 'pq_unsettled':
      // Making or reissuing words: this page's flows only; the vault and the rest of the module keep the general sentence.
      return tr('cloud_w_pq_unsettled_words');
    case 'no_sync_vault':
      return tr('cloud_recovery_no_vault');
    case SWITCHING:
      return tr('cloud_recovery_switching');
    default: {
      // Every word of the module has a sentence; one nobody wrote is the module's own text, never a bare code.
      return tr(accessWordKey(e.code) ?? sentenceKey(e.code));
    }
  }
}
