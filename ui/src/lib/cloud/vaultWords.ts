// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The sync vault in words (cloud-recovery.md 14.2, 14.6, 14.13): one sentence for each word the module
// refuses with or reports, and what the status screen draws from `cloud_vault_status`. A code never reaches
// a person: the words below are the only way a refusal is shown.

import type { TranslationKey } from '$lib/core/i18n';
import type { DevicesState } from '$lib/cloud/moveReminder.svelte';
import { isMobile } from '$lib/core/platform';
import { product } from '$lib/core/product';
import { errorKeyOf } from '$lib/cloud/account';
import { accessWordKey } from '$lib/cloud/accessWords';
import type { CloudAnew, CloudError, CloudVaultExposed, CloudVaultMove, CloudVaultMovePause, CloudVaultRemedy, CloudVaultStatus, CloudVaultWarning } from '$lib/cloud/api';

/** The sentence of each word of a refusal or of `why_not`, by its code (`vault_*`, `anew_*`). */
const WORDS = {
  vault_needs_confirm: 'cloud_w_vault_needs_confirm',
  vault_other_secret: 'cloud_w_vault_other_secret',
  vault_newer: 'cloud_w_vault_newer',
  vault_unreachable: 'cloud_w_vault_unreachable',
  vault_absent: 'cloud_w_vault_absent',
  vault_read_only: 'cloud_w_vault_read_only',
  vault_started_anew: 'cloud_w_vault_started_anew',
  vault_move_anew_pending: 'cloud_w_vault_move_anew_pending',
  vault_move_running: 'cloud_w_vault_move_running',
  vault_move_elsewhere: 'cloud_w_vault_move_elsewhere',
  vault_downgraded: 'cloud_w_vault_downgraded',
  vault_relays_unreachable: 'cloud_w_vault_relays_unreachable',
  vault_server_not_ready: 'cloud_w_vault_server_not_ready',
  vault_not_cloud: 'cloud_w_vault_not_cloud',
  vault_successor_unread: 'cloud_w_vault_successor_unread',
  vault_successor_broken: 'cloud_w_vault_successor_broken',
  vault_other_account: 'cloud_w_vault_other_account',
  // A re-creation that does not start or does not go on (recreate.rs `words`).
  vault_no_room: 'cloud_w_vault_no_room',
  vault_log_broken: 'cloud_w_vault_log_broken',
  vault_types_unknown: 'cloud_w_vault_types_unknown',
  vault_not_holder: 'cloud_w_vault_not_holder',
  vault_move_none: 'cloud_w_vault_move_none',
  vault_move_switched: 'cloud_w_vault_move_switched',
  vault_move_cancelled: 'cloud_w_vault_move_cancelled',
  vault_move_superseded: 'cloud_w_vault_move_superseded',
  // `vault_<pause>` of a look that stopped (anew.rs `told`): the pauses of a course (recreate.rs `paused`).
  vault_quota: 'cloud_vault_paused_quota',
  vault_keys_lost: 'cloud_vault_paused_keys',
  vault_elsewhere: 'cloud_vault_paused_elsewhere',
  vault_not_verified: 'cloud_vault_paused_elsewhere',
  vault_successor_closed: 'cloud_vault_paused_elsewhere',
  vault_escrow_behind: 'cloud_vault_paused_words',
  vault_escrow_refused: 'cloud_vault_paused_words',
  vault_not_converging: 'cloud_vault_paused_disagree',
  vault_old_in_use: 'cloud_vault_paused_old_in_use',
  vault_left: 'cloud_w_vault_left',
  // The words of the seams that a look passes through (anew.rs `to_cloud`): `locked`, `no_identity`, `transport`,
  // `no_host`, `messenger_stopped` have their own words on the page of the cloud (`errorKeyOf`).
  not_supported: 'cloud_w_not_supported',
  vault_moved: 'cloud_w_vault_moved',
  vault_rolled_back: 'cloud_w_vault_rolled_back',
  anew_vault_opens: 'cloud_w_anew_vault_opens',
  anew_vault_opens_leaked: 'cloud_w_anew_vault_opens_leaked',
  anew_not_protected: 'cloud_w_anew_not_protected',
  anew_no_vault: 'cloud_w_anew_no_vault',
  anew_changed: 'cloud_w_anew_changed',
  anew_words_open: 'cloud_w_anew_words_open',
  anew_words_unsaid: 'cloud_w_anew_words_unsaid',
  anew_word_missing: 'cloud_w_anew_word_missing',
  anew_watching: 'cloud_w_anew_watching',
  anew_vault_in_use: 'cloud_w_anew_vault_in_use',
  anew_running: 'cloud_w_anew_running',
  anew_restore_pending: 'cloud_w_anew_restore_pending',
  anew_none: 'cloud_w_anew_none',
  anew_deleting: 'cloud_w_anew_deleting',
  anew_superseded: 'cloud_w_anew_superseded',
  anew_joined: 'cloud_w_anew_joined',
  anew_root_lost: 'cloud_w_anew_root_lost',
  anew_delete_unconfirmed: 'cloud_w_anew_delete_unconfirmed',
  anew_delete_not_waiting: 'cloud_w_anew_delete_not_waiting',
  anew_delete_stale: 'cloud_w_anew_delete_stale',
  anew_delete_root: 'cloud_w_anew_delete_root',
  anew_delete_early: 'cloud_w_anew_delete_early',
} as const satisfies Record<string, TranslationKey>;

/** The `why_not` words of the status that carry no prefix: the status says `needs_confirm`, the refusal `vault_needs_confirm`. */
const WHY_NOT_PREFIXED = new Set([
  'needs_confirm', 'other_secret', 'newer', 'unreachable', 'downgraded', 'moved', 'rolled_back', 'started_anew',
]);

/** The sentence of a code of a refusal or of `why_not`, or null for a word this screen does not know. */
export function wordKey(code: string | null | undefined): TranslationKey | null {
  if (!code) return null;
  const full = WHY_NOT_PREFIXED.has(code) ? `vault_${code}` : code;
  return (WORDS as Record<string, TranslationKey>)[full] ?? (errorKeyOf(code) as TranslationKey | null);
}

/** The sentence of any code of the cloud screens; one nobody wrote a sentence for gets the general one, never the developer's text. */
export function sentenceKey(code: string | null | undefined): TranslationKey {
  return wordKey(code) ?? accessWordKey(code ?? '') ?? 'cloud_w_unknown';
}

/** Every code with a sentence of its own: what a test walks. */
export const KNOWN_CODES: string[] = Object.keys(WORDS);

/** A word of the vault as a code (`vault_downgraded`) or inside a text (`vault_downgraded: the account has …`). */
const WORD_IN_TEXT = /(?:^|[\s:(])((?:vault|anew)_[a-z_]+): /;

/**
 * The word of the vault a refusal carries, wherever it comes from: a `CloudError` of the module (its code), an
 * error of the core whose text is the module's (`sync_join_vault`: `other` with `vault_downgraded: …`), or the
 * last error of the cycle. Only a word with a sentence of its own: null for anything else.
 */
export function vaultWordOf(e: unknown): string | null {
  const known = (code: string | null | undefined) => (code && Object.hasOwn(WORDS, code) ? code : null);
  if (typeof e === 'string') return known(WORD_IN_TEXT.exec(e)?.[1]);
  if (e == null || typeof e !== 'object') return null;
  const { code, message } = e as { code?: unknown; message?: unknown };
  if (typeof code === 'string' && known(code)) return code;
  return typeof message === 'string' ? known(WORD_IN_TEXT.exec(message)?.[1]) : null;
}

/**
 * A refusal in words; a word nobody wrote a sentence for gets the general one: neither its code nor the developer's text
 * is shown. `everyKind`: this app holds every kind of record (`holdsEveryKind`), for `vault_types_unknown`.
 */
export function refusalText(e: CloudError, tr: (key: TranslationKey) => string, everyKind = EVERY_KIND): string {
  // Every word of the module has a sentence; one of the words flow (`pq_unsettled`) is found through `sentenceKey`.
  // A word of the vault that came inside the text of another error (a join refused by the core) is said too.
  const word = vaultWordOf(e) ?? e.code;
  // Kinds of records this app does not hold: the sentence is this app's (QA 2026-12-10, E1).
  if (word === 'vault_types_unknown') return tr(typesUnknownKey(everyKind));
  return tr(sentenceKey(word));
}

/**
 * The manifest the person may say «this vault is mine» to: the status stands refused with `downgraded` and names
 * the manifest it read (`refused_manifest`, the sha256 in hex) — what `accept_v1` of the join takes. Null otherwise.
 */
export function acceptableOf(s: CloudVaultStatus | null): string | null {
  const m = s?.why_not === 'downgraded' ? s.refused_manifest : null;
  return m && /^[0-9a-f]{64}$/i.test(m) ? m : null;
}

const EXPOSED = {
  passphrase_v1: 'cloud_vault_exp_passphrase_v1',
  rewrapped_only: 'cloud_vault_exp_rewrapped_only',
  escrow_shares: 'cloud_vault_exp_escrow_shares',
  pq_reset: 'cloud_vault_exp_pq_reset',
  origin_unverified: 'cloud_vault_exp_origin_unverified',
} as const satisfies Record<CloudVaultExposed, TranslationKey>;

/** The reasons the vault is not closed, in words; a reason of a newer backend is left out. */
export function exposedKeys(list: readonly string[]): TranslationKey[] {
  return list.flatMap((x) => ((EXPOSED as Record<string, TranslationKey>)[x] ? [(EXPOSED as Record<string, TranslationKey>)[x]] : []));
}

const WARNING = {
  vault_v1: 'cloud_vault_warn_vault_v1',
  vault_rewrapped: 'cloud_vault_warn_vault_rewrapped',
  vault_exposed: 'cloud_vault_warn_vault_exposed',
} as const satisfies Record<CloudVaultWarning, TranslationKey>;

/** What the sync settings warn of; the «protected» mark of a chat speaks of messages only (row 107). */
export function warningKey(w: string | null | undefined): TranslationKey | null {
  return w ? ((WARNING as Record<string, TranslationKey>)[w] ?? null) : null;
}

/** The sentence of a pause of a re-creation or of a start anew. */
export function pauseKey(p: CloudVaultMovePause | string | null | undefined): TranslationKey | null {
  switch (p) {
    case null:
    case undefined:
      return null;
    case 'quota':
      return 'cloud_vault_paused_quota';
    case 'read_only':
      return 'cloud_w_vault_read_only';
    case 'offline':
      return 'cloud_vault_paused_offline';
    case 'locked':
      return 'cloud_vault_paused_locked';
    case 'no_identity':
    case 'key_unreadable':
    case 'keys_lost':
      return 'cloud_vault_paused_keys';
    case 'log_broken':
    case 'not_holder':
    case 'elsewhere':
    case 'not_verified':
    case 'successor_closed':
      return 'cloud_vault_paused_elsewhere';
    case 'escrow_behind':
    case 'escrow_refused':
      return 'cloud_vault_paused_words';
    case 'not_converging':
      return 'cloud_vault_paused_disagree';
    case 'old_in_use':
      return 'cloud_vault_paused_old_in_use';
    default:
      return 'cloud_vault_paused_wait';
  }
}

/** What the card of the vault says of the state itself. */
export type VaultKind = 'hidden' | 'own' | 'closed' | 'warning' | 'blocked' | 'unknown' | 'waits';

/** A vault of the first kind waits for a copy of the key outside this device before it is locked under that key (`rewrap_waits_copy`). */
export function waitsCopy(s: CloudVaultStatus | null): boolean {
  return s?.rewrap_waits_copy === true && s.storage === 'cloud';
}

/**
 * The state the card draws, from `cloud_vault_status`: nothing where sync is bound nowhere and no start anew
 * is told; the user's own storage; a vault that does not open (`blocked`: `why_not`); a closed vault; a vault the
 * warning names (still under the old passphrase, or another way leads to its key); a vault this device could
 * not open (`unknown`).
 */
export function vaultKind(s: CloudVaultStatus | null): VaultKind {
  if (!s) return 'hidden';
  if (s.why_not) return 'blocked';
  // A start anew that ran or stands elsewhere says its own words on the card; the state row speaks of the vault in use.
  if (s.anew && s.anew.stage !== 'none' && !s.opens) return 'blocked';
  if (s.storage === 'none') return 'hidden';
  if (s.storage === 'own') return 'own';
  if (s.warning) return 'warning';
  if (s.closed) return 'closed';
  if (s.vault === 'unknown') return 'unknown';
  return waitsCopy(s) ? 'waits' : 'hidden';
}

/**
 * The remedy of the warning, when it is one this screen knows: a button of this device, or where the new words are
 * issued (`reissue_words_elsewhere`, a line with no button: the card said nothing at all there, row 230).
 */
export function remedyOf(s: CloudVaultStatus): CloudVaultRemedy | null {
  const r = s.remedy;
  return r === 'recreate' || r === 'reissue_words' || r === 'reissue_words_elsewhere' || r === 'confirm_device' ? r : null;
}

/**
 * The four steps for trusted people set up on this device whose set stands in the way of the vault (№12 of the review
 * of 2026-12-12, the owner's word of that day): a new seed phrase issued while they are set up goes to them again, and
 * «issue a new seed phrase first» came back each time. 1 — turn them off, 2 — issue a new seed phrase, 3 — re-encrypt
 * the vault, 4 — add them again.
 */
export type TrustedStep = 1 | 2 | 3 | 4;

/** The first step not done yet, as the status says it (`trusted_step`); null without steps. */
export function trustedStep(s: CloudVaultStatus | null | undefined): TrustedStep | null {
  const n = s?.trusted_step;
  return n === 1 || n === 2 || n === 3 || n === 4 ? n : null;
}

/** The lines of the four steps, in their order. */
export const TRUSTED_STEP_KEYS = ['cloud_vault_steps_off', 'cloud_vault_steps_words', 'cloud_vault_steps_recreate', 'cloud_vault_steps_back'] as const;

/** The page of the trusted people, where they are turned off and added again. */
export const TRUSTEES_HREF = '/cloud/trustees';

/** Where «Start» of the steps leads: the trusted people (steps 1 and 4), the seed phrase (2), the re-encryption (3). */
export function stepWay(step: TrustedStep): 'trustees' | 'words' | 'recreate' {
  if (step === 2) return 'words';
  if (step === 3) return 'recreate';
  return 'trustees';
}

/**
 * What is said with `reissue_words_elsewhere` (№13 of the review of 2026-12-12): where a new seed phrase issued here
 * lets this device re-encrypt the vault (`reissue_here`), the owner's sentence and «New seed phrase» (`words`); where
 * the vault keeps kinds of records this app does not hold, that it is re-encrypted — and the seed phrase issued anew,
 * if the device that keeps it is gone — in Veydan Space on a computer, or that the app is updated, where it holds every
 * kind; else the device that keeps the seed phrase, as before. A new seed phrase is never offered where nothing could
 * follow it here.
 */
export function elsewhereLines(s: CloudVaultStatus, everyKind: boolean): { keys: TranslationKey[]; words: boolean } {
  if (s.reissue_here) return { keys: ['cloud_vault_remedy_reissue_here'], words: true };
  if (s.types_unknown?.length) {
    return everyKind
      ? { keys: ['cloud_vault_remedy_reissue_elsewhere', typesUnknownKey(true)], words: false }
      : { keys: ['cloud_vault_remedy_reissue_in_space'], words: false };
  }
  return { keys: ['cloud_vault_remedy_reissue_elsewhere'], words: false };
}

/**
 * An app of an older build on one of the devices still writes the copy under the 12 words, and that copy names the
 * vault before a re-creation (`escrow_old_build`, cloud-recovery.md 14.3, row 117): said on every device of the vault,
 * with its two ways out — new words, or the person's word that the device is updated or gone
 * (`cloud_vault_old_build_gone`). While it stands the old vault of a re-creation is not deleted.
 */
export function oldBuild(s: CloudVaultStatus | null): boolean {
  return s?.escrow_old_build === true;
}

/** A pause of a re-creation whose way out is new words (`way_out = recovery_key_reissue`, with `escrow_behind`). */
export function pauseOffersWords(m: CloudVaultMove | null | undefined): boolean {
  return !!m?.paused && m.way_out === 'recovery_key_reissue';
}

/**
 * Why to re-encrypt a vault made before 5.3.0 (`vault_v1`, `vault_rewrapped`): it completes the move to post-quantum
 * protection (row 229: the texts never said why). Said under the warning and in the confirmation of the start; a vault
 * made since (`born`) never has these warnings, and one exposed another way (`vault_exposed`) says its own reasons.
 */
export function whyKey(s: CloudVaultStatus | null): 'cloud_vault_recreate_why' | null {
  return s?.warning === 'vault_v1' || s?.warning === 'vault_rewrapped' ? 'cloud_vault_recreate_why' : null;
}

/**
 * The paragraphs of the confirmation of a re-creation: why, for a vault made before 5.3.0 (`whyKey`); what it does;
 * the other devices by their cards, as the reminder in the settings says them (`devicesState`): those still to update
 * by name (`{names}`), nothing when all run 5.3.0 or later, the general line to update them first when the list is not
 * known (an older build there stops syncing, 14.8, row 56; QA of rc.3, D2: the line stood when all were updated); and
 * the older build that still writes the copy under the words, when the status names one (row 117).
 */
export function recreateConfirmKeys(s: CloudVaultStatus | null, others: DevicesState = null): TranslationKey[] {
  const why = whyKey(s);
  const update: TranslationKey[] = others?.all ? [] : others ? ['cloud_move_update_first'] : ['cloud_vault_recreate_update'];
  return [...(why ? [why] : []), 'cloud_vault_recreate_confirm', ...update, ...(oldBuild(s) ? (['cloud_vault_old_build'] as const) : [])];
}

/**
 * A re-creation of the vault may be offered: the remedy says so, none runs here, a start here is not checking the
 * vault, and no other device is re-encrypting it (QA 2026-12-10, R4-4: Chat offered the button while the computer
 * carried the vault).
 */
export function canRecreate(s: CloudVaultStatus): boolean {
  if (remedyOf(s) !== 'recreate' || startChecks(s)) return false;
  return !s.move || s.move.stage === 'ended' || s.move.stage === 'deleted' || (s.move.stage === 'none' && !s.move.elsewhere);
}

/** A start of a re-encryption reads the vault on this device: no course yet (`move.step = checking`, 14.6). */
export function startChecks(s: CloudVaultStatus | null): boolean {
  return s?.move?.stage === 'none' && s.move.step === 'checking';
}

/**
 * The count of a re-encryption for its line (14.6, `move.done`, `move.total`): what is copied, and about how many the
 * old vault holds once the backend knows it — listed before the first round copies anything, which alone takes nearly
 * all the time (row 228: the owner's vault of 2.4 GB, over an hour, «Copied: 1200» said nothing of how long). The total
 * is never shown below what is copied; none while it is 0 (QA 2026-12-10, R4-2: «0 of 0»).
 */
export function moveCount(m: CloudVaultMove): { done: number; total: number | null } {
  const done = Math.max(0, m.done || 0);
  return { done, total: m.total > 0 ? Math.max(m.total, done) : null };
}

/**
 * The sentence of a re-encryption of this device, by its stage and the step its pass is at (`move.step`, 14.6): each
 * step in words, and a count of what is copied that only grows, «of about» a total once one is known (`moveCount`).
 */
export function moveLineKey(m: CloudVaultMove, notMovedHere = false): TranslationKey {
  switch (m.stage) {
    case 'made':
      return 'cloud_vault_move_preparing';
    case 'carrying': {
      if (m.step === 'verifying') return 'cloud_vault_move_verifying';
      if (m.step === 'switching') return 'cloud_vault_move_switching';
      const of = moveCount(m).total !== null;
      // Between two passes, or one paused: what is copied stands, and the course goes on by itself.
      if (m.step || m.paused) return of ? 'cloud_vault_move_carrying_of' : 'cloud_vault_move_carrying';
      return of ? 'cloud_vault_move_waiting_of' : 'cloud_vault_move_waiting';
    }
    case 'switched':
      return notMovedHere ? 'cloud_w_vault_moved' : 'cloud_vault_move_switched';
    // The old copy was deleted, by this device or another one of the account (RE-2): said for a week, with its date.
    case 'deleted':
      return 'cloud_vault_move_deleted';
    default:
      return 'cloud_vault_move_deleting';
  }
}

/**
 * The re-encryption switched to the new vault and this device has not moved into it yet (`why_not = moved`): one
 * sentence says both, the one of this device («…This device moves to it at its next sync», as the line of the
 * course: `moveLineKey(m, true)`), and the state row says no other. Two said «The vault is re-encrypted» one under
 * the other (QA 2026-12-10 round 3, RE-1). Once the device moved, the line of the course says when the old copy goes.
 */
export function notMovedHere(s: CloudVaultStatus | null): boolean {
  return s?.why_not === 'moved' && s.move?.stage === 'switched';
}

/** A pass of the re-encryption works on this device now: the notice turns (a course just made goes on at once). */
export function moveRuns(m: CloudVaultMove): boolean {
  if (m.paused) return false;
  return m.stage === 'made' || (m.stage === 'carrying' && !!m.step);
}

/**
 * What the card stands on, as one word: a refusal said under one state is taken away once the status says another
 * (QA 2026-12-10, R4-4: the red refusal of a start stayed under the course that followed it).
 */
export function stateKey(s: CloudVaultStatus | null): string {
  if (!s) return '';
  const m = s.move;
  return [vaultKind(s), s.remedy ?? '', s.why_not ?? '', s.anew?.stage ?? '', m?.stage ?? '', m?.elsewhere ? 'elsewhere' : '', m?.paused ?? ''].join('|');
}

/**
 * This app holds every kind of record a vault of Veydan Cloud keeps: Space on a computer, which has every module.
 * Space on a phone has no browser and no SSH, Chat has no notes and no passwords (products.json); Notes and Pass have
 * no Veydan Cloud.
 */
export function holdsEveryKind(productId: string, mobile: boolean): boolean {
  return productId === 'space' && !mobile;
}

/** Whether this build holds every kind of record (`holdsEveryKind`). */
export const EVERY_KIND = holdsEveryKind(product.id, isMobile);

/**
 * The sentence of a vault that keeps kinds of records this app does not hold (`types_unknown`, the refusal
 * `vault_types_unknown`; cloud-recovery.md 14.3, «Кто начинает»): where the app holds every kind they come from a newer
 * version, and the app is updated; elsewhere the vault is re-encrypted in Space on a computer connected to it.
 */
export function typesUnknownKey(everyKind: boolean): 'cloud_w_vault_types_unknown' | 'cloud_vault_types_in_space' {
  return everyKind ? 'cloud_w_vault_types_unknown' : 'cloud_vault_types_in_space';
}

/**
 * That sentence stands where the button of a re-encryption would: the device knows the vault keeps kinds this app
 * does not hold, the warning has no other remedy here, and no re-encryption runs here or on another device.
 */
export function typesUnknownShown(s: CloudVaultStatus | null): boolean {
  if (!s?.types_unknown?.length || remedyOf(s) !== null) return false;
  return !s.move || s.move.stage === 'ended' || (s.move.stage === 'none' && !s.move.elsewhere);
}

/** What the screen of «delete the old vault anyway» shows, or null when the status offers no such word. */
export interface DeleteOldView {
  readAt: number;
  marks: { device: string; name: string | null; at: number | null }[];
  writtenAfter: boolean;
  mayLose: ('rows_not_pulled' | 'files_not_downloaded')[];
}

export function deleteOldView(s: CloudVaultStatus | null): DeleteOldView | null {
  const w = s?.anew?.way_out;
  if (!w || s?.anew?.paused !== 'old_in_use') return null;
  return {
    readAt: w.read_at,
    marks: w.marks.map((m) => ({ device: m.device, name: m.name || null, at: m.at > 0 ? m.at : null })),
    writtenAfter: w.written_after,
    mayLose: w.may_lose,
  };
}

/** The status shown again after `anew_delete_stale`: the word is not kept, the list changed. */
export function isStale(e: CloudError): boolean {
  return e.code === 'anew_delete_stale';
}

/** What the person is asked before a start anew, and what the command takes. */
export interface AnewStart {
  manifest: string;
  noOtherDevice: true;
  wordsLost: boolean;
}

/** The arguments of `cloud_vault_start_anew`, or null while the screen may not send: nothing offered, or a word unsaid. */
export function startArgs(a: CloudAnew | null | undefined, said: { noOtherDevice: boolean; wordsLost: boolean }): AnewStart | null {
  if (!a || a.stage !== 'none' || !a.offered || !a.manifest) return null;
  if (!said.noOtherDevice) return null;
  if (a.escrow === 'stands' && !said.wordsLost) return null;
  return { manifest: a.manifest, noOtherDevice: true, wordsLost: a.escrow === 'stands' && said.wordsLost };
}

/** Which part of the screen of a start anew the status asks for. */
export type AnewPhase = 'offer' | 'refused' | 'running' | 'elsewhere' | null;

export function anewPhase(a: CloudAnew | null | undefined): AnewPhase {
  if (!a) return null;
  switch (a.stage) {
    case 'none':
      return a.offered ? 'offer' : a.why_not ? 'refused' : null;
    case 'made':
    case 'switched':
    case 'deleting':
      return 'running';
    case 'elsewhere':
      return 'elsewhere';
    default:
      return null;
  }
}

/**
 * Whether the card looks at the vault again by itself. Every look of `cloud_vault_status` is the one the person
 * asks for (it forgets the silence of the relays, runs the app's look and takes the vault lane), so it is made only
 * while the Sync tab is seen and something goes on: a start anew running or deleting, a re-creation carrying,
 * or the screen of the deletion open. Otherwise the card reads once, on opening.
 */
export function shouldPoll(s: CloudVaultStatus | null, o: { visible: boolean; deleteOpen: boolean }): boolean {
  if (!o.visible) return false;
  if (o.deleteOpen) return true;
  const a = s?.anew?.stage;
  if (a === 'made' || a === 'switched' || a === 'deleting') return true;
  const m = s?.move?.stage;
  return m === 'made' || m === 'carrying' || m === 'switched' || m === 'deleting' || startChecks(s);
}

/** The three texts of a running start anew: the old vault already being deleted (no undo), a date known, or not yet. */
export function runningKey(a: CloudAnew): 'cloud_anew_deleting_now' | 'cloud_anew_running' | 'cloud_anew_running_nodate' {
  if (a.stage === 'deleting') return 'cloud_anew_deleting_now';
  return a.delete_at && a.delete_at > 0 ? 'cloud_anew_running' : 'cloud_anew_running_nodate';
}

/**
 * How a device that left its mark in the old vault is called: its name when one is known (the mark's own, else the
 * cached list of the account's devices), else «Device xxxxxxxx». It is never «unknown»: a device that left a mark in
 * the old vault never joined the new one, so the new vault's list would make nearly every mark a stranger.
 */
export function markLabel(m: { device: string; name: string | null }, known: { id: string; name: string }[] | null): { name: string } | { id: string } {
  const name = m.name || known?.find((d) => d.id === m.device)?.name;
  return name ? { name } : { id: m.device.slice(0, 8) };
}

/** Whether the card reads the status now: the Sync tab has just been shown (and the page did not hand it a status). */
export function readOnShow(visible: boolean, wasVisible: boolean): boolean {
  return visible && !wasVisible;
}

/** The sentence of a start anew made on another device: without a date when the start's time is not known. */
export function elsewhereKey(a: CloudAnew): 'cloud_anew_elsewhere' | 'cloud_anew_elsewhere_nodate' {
  return a.at && a.at > 0 && a.delete_at && a.delete_at > 0 ? 'cloud_anew_elsewhere' : 'cloud_anew_elsewhere_nodate';
}

/** `anew_joined` of the undo: another device wrote into the new vault, and the person is asked once more (`dropNew`). */
export function asksDropNew(e: CloudError): boolean {
  return e.code === 'anew_joined';
}
