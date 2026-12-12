// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// When the screens of the post-quantum protection show and when they are done, decided from
// `messenger_pq_status` alone (internal/pq-plan.md, D27, D30, D31, rows 24, 129).

import type { MessengerMessage, PqKeyChange, PqMark, PqStatus } from '../api';

/** A copy of the secret of now is kept outside this device: the backup line or the 12 words carry it. */
export function copyKept(s: PqStatus): boolean {
  return lineKept(s) || wordsKept(s);
}

/** The generation of the secret of now: the greater of the one held and the one of the record of the account. */
function needed(s: PqStatus): number {
  return Math.max(s.generation ?? 0, s.record_generation ?? 0);
}

/**
 * What another device of the account says its copy carries counts when it carries the secret of now. Those marks are
 * set on the word of a person there (the tick «I have saved it», №1 of the review of 2026-12-12) and say «without the
 * secret» while that device keeps a secret the account does not stand for (№23): they count as a copy made here does.
 */
function elsewhereKept(s: PqStatus, generation: number | null | undefined): boolean {
  return (generation ?? 0) > 0 && (generation ?? 0) >= needed(s);
}

/**
 * This device holds a secret the account does not stand for: it is to be confirmed and keeps one of its own (two devices
 * made one each under one generation, and the other's stands; or an older one). The copies it made carry that secret,
 * never the account's, whatever their number (№23 of the review of 2026-12-12).
 */
export function foreignSecret(s: PqStatus): boolean {
  return s.state === 'needs_confirm' && s.holds_secret;
}

/** A key backup kept from this device carries the secret of now: its generation known, not before the secret, and of the account's secret. */
function lineHere(s: PqStatus): boolean {
  return (s.backup_generation ?? 0) > 0 && !s.backup_predates && !foreignSecret(s);
}

/**
 * What this device knows of the one escrow of the 12 words: they carry the secret of now (`kept`), they do not (`not`),
 * or nothing that decides (`null`: none known here, one of an older generation, or one written by a device that keeps a
 * secret the account does not stand for — another device that wrote them since may know better).
 */
function wordsHere(s: PqStatus): 'kept' | 'not' | null {
  const g = s.escrow_generation;
  if (g == null || foreignSecret(s)) return null;
  if (g > 0 && g < needed(s)) return null;
  return g > 0 && !s.escrow_predates ? 'kept' : 'not';
}

/**
 * A key backup carries the secret of now: one kept from here (its generation known and not before the secret), or one
 * another device of the account issued, as its card in the sync vault says (`backup_elsewhere`). Backups are strings
 * of their own: any one that carries the secret is a copy.
 */
export function lineKept(s: PqStatus): boolean {
  return lineHere(s) || elsewhereKept(s, s.backup_elsewhere);
}

/**
 * The 12 words in force carry the secret of now: words issued before it (5.2 and earlier) do not, and are issued anew.
 * There is one escrow of the words for the account: what this device wrote or read of it decides; a device that knows
 * nothing of it here, or knows only words of an older generation, takes what another device of the account says it
 * wrote (`escrow_elsewhere`, its card): words of the secret of now were written after those. A device whose words were
 * replaced on another one knows nothing of the words in force: the messenger drops its note (`escrow_generation` null),
 * and the card of the device that issued them decides (№3 of the review of 2026-12-12, the review of the seams).
 */
export function wordsKept(s: PqStatus | null | undefined): boolean {
  if (!s) return false;
  const here = wordsHere(s);
  if (here) return here === 'kept';
  return elsewhereKept(s, s.escrow_elsewhere);
}

/** Where a copy that carries the secret of now is known from: this device (`here`), another device of the account (`elsewhere`), or none. */
export function keptWhere(s: PqStatus, which: 'line' | 'words'): 'here' | 'elsewhere' | null {
  if (which === 'line') {
    if (lineHere(s)) return 'here';
    return elsewhereKept(s, s.backup_elsewhere) ? 'elsewhere' : null;
  }
  const here = wordsHere(s);
  if (here) return here === 'kept' ? 'here' : null;
  return elsewhereKept(s, s.escrow_elsewhere) ? 'elsewhere' : null;
}

/**
 * The vault of Veydan Cloud this device syncs into was made before 5.3.0 and is not re-encrypted yet (row 233 of §11 of
 * internal/pq-plan.md): the update only wrapped it again, under the key of the protection, and its data stays under the
 * old key until the person re-encrypts it on the page of Veydan Cloud (cloud-recovery.md 14.8). What the module of the
 * vault told the messenger (`vault`): `v1`, or `rewrapped` and not closed — the warnings `vault_v1`, `vault_rewrapped`
 * of the card. Nothing for a vault made since, the person's own storage, no vault, or a product without Veydan Cloud.
 */
export function vaultStepLeft(s: PqStatus | null | undefined): boolean {
  const v = s?.vault;
  if (!v || v.bound === false || v.closed) return false;
  return v.vault === 'v1' || v.vault === 'rewrapped';
}

/** The secret came to this device from elsewhere (another device, the 12 words, a key backup): its copies were made elsewhere, if at all. */
export function broughtHere(s: PqStatus): boolean {
  return s.origin === 'link' || s.origin === 'words' || s.origin === 'backup';
}

/**
 * What the row of a copy says (row 24 of the plan): it carries the protection (`ok`, made here; `ok_elsewhere`, made on
 * another device of the account), it was made before the secret of now (`old`), trusted people hold parts of the words
 * (`withheld`, the words only), none is known (`none`: this device made the secret, made no copy of it, and no other
 * device told of one yet — said as that, never «not made»: a backup of before the protection, or one another device
 * made since its last card, may well be there, F2/D4 of the second QA of 2026-12-10), or nothing is known of it here
 * (`unknown`: the secret was brought to this device, and no device of the account told of a copy). A generation not
 * known is never read as «before the secret».
 */
export type CopyRow = 'ok' | 'ok_elsewhere' | 'old' | 'withheld' | 'none' | 'unknown';

export function copyRow(s: PqStatus, which: 'line' | 'words'): CopyRow {
  const where = keptWhere(s, which);
  if (where) return where === 'here' ? 'ok' : 'ok_elsewhere';
  if (which === 'words') {
    if (s.escrow_withheld === 'shares') return 'withheld';
    if (s.escrow_withheld) return 'old';
    if (s.escrow_generation != null || s.escrow_elsewhere != null) return 'old';
  } else if (s.backup_generation != null || s.backup_elsewhere != null) {
    return 'old';
  }
  return broughtHere(s) ? 'unknown' : 'none';
}

/** What the row of a copy offers to do: make it again, or make one. */
export type CopyOffer = 'msg_pq_reissue_words' | 'msg_pq_reissue_line' | 'msg_pq_save_words' | 'msg_pq_line_make';

/**
 * What the row of a copy offers (row 24; F2/D4 of the second QA of 2026-12-10): a copy known to be there without the
 * protection key (`old`) is made «again»; where none is known (`none`: this device made the secret and has heard of no
 * copy) one is made — not «again», as nothing says there was one; nothing over a copy that carries the key, nor where
 * this device cannot know (`unknown`), nor over words whose parts trusted people hold (`withheld`): new words would go
 * to them without the key again (rows 276, 277 of §11 of internal/pq-plan.md; the card leads to the steps instead,
 * `withheldFix`).
 */
export function copyOffer(row: CopyRow | null, which: 'line' | 'words'): CopyOffer | null {
  if (row === 'old') return which === 'words' ? 'msg_pq_reissue_words' : 'msg_pq_reissue_line';
  if (row === 'none') return which === 'words' ? 'msg_pq_save_words' : 'msg_pq_line_make';
  return null;
}

/**
 * The row of the key backup on the card of the copies (PqCopies; №2 of the review of 2026-12-12): what it says, whether
 * the backup being made stands under it (`form`), and what it offers. A backup being made stays on the card until the
 * person says it is kept (`making` ends then), whatever the status says meanwhile — a card of another device that comes,
 * or the word itself: it was hidden the moment the making counted as a copy, before it could be copied. The row says the
 * copy carries the key only from the status, which counts a backup made here only after that word. No offer while one
 * is being made.
 */
export function lineRow(s: PqStatus, making: boolean): { row: CopyRow; form: boolean; offer: CopyOffer | null } {
  const row = copyRow(s, 'line');
  return { row, form: making, offer: making ? null : copyOffer(row, 'line') };
}

/**
 * Whether the card of the copies says that a copy made before the protection brings back the account but not its
 * protection, and is to be made again (F2/D4 of the second QA of 2026-12-10): only where such a copy is known (a row
 * `old`). Over copies that carry the key, or none known, it read as a warning about nothing. `null`: a row not shown.
 */
export function oldCopyNote(rows: (CopyRow | null)[]): boolean {
  return rows.includes('old');
}

/**
 * New 12 words would carry no protection key either (rows 276, 277 of §11 of internal/pq-plan.md, the live check of
 * 2026-12-12): the module of Cloud says `shares` only while the trusted people in place would get their parts without
 * it again, and says it before any words are issued. The mandatory screen then goes the way of the key backup at once,
 * and nothing offers new words; the words in force carrying the key settle it.
 */
export function wordsWithheld(s: PqStatus | null | undefined): boolean {
  return !!s && s.escrow_withheld === 'shares' && !wordsKept(s);
}

/** The card of the vault of Veydan Cloud, on the page of the module. */
export const VAULT_STEPS_HREF = '/cloud?section=sync-vault';

/**
 * Whether the card of the copies leads from words whose parts trusted people hold (`withheld`) to the card of the vault
 * of Veydan Cloud (`VAULT_STEPS_HREF`), which says the four steps that end it (turn them off, a new seed phrase, the
 * re-encryption, add them again): only where this device is bound to such a vault, as the module of the vault told the
 * messenger (`vault`); not for the person's own storage, no vault, or nothing told yet — the card there has no steps.
 */
export function withheldFix(s: PqStatus | null | undefined): boolean {
  const v = s?.vault;
  if (!s || !v || v.bound === false || copyRow(s, 'words') !== 'withheld') return false;
  return v.vault === 'v1' || v.vault === 'rewrapped' || v.vault === 'v2';
}

/**
 * What the screen says of 12 words written without the protection key on purpose (F18 of the QA of 2026-12-10):
 * trusted people hold parts of them (`shares`: the key backup or another device carries the key); for the other words
 * (`shares_unknown`: issued before it could be told that nobody holds a part, `answers`, `set_before_protection`) new
 * words carry it, and the sentence leads to them. Nothing for words that carry it.
 */
export function withheldNote(s: PqStatus | null | undefined): 'msg_pq_words_withheld' | 'msg_pq_words_reissue' | null {
  const why = s?.escrow_withheld;
  if (!why || wordsKept(s)) return null;
  return why === 'shares' ? 'msg_pq_words_withheld' : 'msg_pq_words_reissue';
}

/**
 * What a sign-out and a reset of the lock say of the protection key (D19, row 24): it leaves this device with the
 * key, and a copy of it is kept (`kept`: the 12 words or a key backup carry the secret of now, made here or on another
 * device of the account) or not (`none`). Nothing where this device holds no secret, while the status is not read,
 * and where nothing is known: a secret brought to this device whose copies no device of the account told of may well
 * have them (F2 of the QA of 2026-12-10: no warning says «no copy» of an account that has one).
 */
export function goneCopy(s: PqStatus | null | undefined): 'kept' | 'none' | null {
  // A device that keeps a secret the account does not stand for: its own copies carry that one (`lineKept`, `wordsKept`
  // leave them out), and only a copy another device told of is of the account's key (№23 of the review of 2026-12-12).
  if (!isStatus(s) || !s.holds_secret) return null;
  if (copyKept(s)) return 'kept';
  return copyRow(s, 'line') === 'unknown' && copyRow(s, 'words') === 'unknown' ? null : 'none';
}

/** The device holds no secret it can read: it is to be confirmed, or what it stores does not read. */
export function needsConfirm(s: PqStatus): boolean {
  return s.state === 'needs_confirm' || s.unreadable;
}

/**
 * How the protection came on an account, as the status tells it (`origin`): made here (`created`), brought
 * by a linked device (`link`), by the 12 words (`words`) or by a key backup (`backup`), or not known. The
 * last three arrive with a copy of the key already outside this device, so they need no copy screen;
 * `unknown` counts as `created`, the safe side; a status with no `origin` keeps the old behaviour.
 */
export type PqOrigin = 'created' | 'link' | 'words' | 'backup' | 'unknown';

/** What the status carries beside its state once Rust turns the protection on by itself. */
export interface PqHints {
  origin?: PqOrigin;
  /** The protection is being turned on right now (the reason it waits, or just that it is under way). */
  enabling?: string | null;
}

/** What «Done» stored: the generation of the secret it was done for. A greater generation asks again. */
export interface PqDone { generation: number }

/** The status has the shape of a status (an unknown command in a preview answers `[]`, a failed read nothing). */
export function isStatus(s: unknown): s is PqStatus {
  return !!s && typeof s === 'object' && typeof (s as { state?: unknown }).state === 'string';
}

/** Whether what was done covers the secret of now. */
export function isDone(s: PqStatus, done: PqDone | null | undefined): boolean {
  return !!done && done.generation === (s.generation ?? 0);
}

/**
 * The mandatory screen: `wait` (the protection is being turned on: nothing to do yet, and no copy to make of
 * a key that does not exist), `confirm` (this device is to be confirmed first), `copy` (the screen of D30 that
 * has not been dealt with for the secret of now), or `null`. Once dealt with (`done`, of this generation) it
 * does not come back; a new generation, or a device that lost its secret, asks again. A status that is not
 * one shows nothing. A secret that came with its copy (`origin` `link`, `words`, `backup`) needs no copy
 * screen; `created` and `unknown` force it; no `origin` keeps today's rule. `off` with nothing turning it on
 * shows nothing.
 */
export function requiredScreen(s: PqStatus | null | undefined, done: PqDone | null | undefined, hints: PqHints = {}): 'wait' | 'confirm' | 'copy' | null {
  if (!isStatus(s)) return null;
  // Only a device without the protection waits on a screen: an `unpublished` one has its key and it works here; the servers
  // that do not answer are told by a quiet strip (`unpublishedStrip`), nothing is shut.
  if (hints.enabling && s.state !== 'unpublished') return 'wait';
  if (needsConfirm(s)) return 'confirm';
  if (s.state === 'off') return null;
  // A device that took another secret by itself (the same generation, other words): the copies it knew are forgotten,
  // so what was done before covers nothing — unless a copy of the secret of now is known all the same (another device of
  // the account told of one). The status says the marks were forgotten (`copies_forgotten`): a device that never noted a
  // copy of its own and closed the screen on a copy made on another device is done like any other (№3 of the review of
  // 2026-12-12: the screen came back after «Done», and after every restart).
  if (copiesForgotten(s) && !!done && !copyKept(s)) return 'copy';
  if (hints.origin === 'link' || hints.origin === 'words' || hints.origin === 'backup') return null;
  return isDone(s, done) ? null : 'copy';
}

/**
 * The copies this device had noted were forgotten when another secret took the place of its own under the same
 * generation, and none was noted since: the status says so (`copies_forgotten`). Never inferred from missing marks: a
 * device that never noted a copy (its copy was made on another device) has forgotten nothing.
 */
export function copiesForgotten(s: PqStatus): boolean {
  return s.copies_forgotten === true;
}

/**
 * What `pq.copies` (`{backup_generation, escrow_generation, copies_forgotten}`) tells, put into the status without reading
 * it whole: a copy of a generation not below the secret of now no longer «predates» it — unless this device keeps a
 * secret the account does not stand for (`foreignSecret`): its copies carry that one. A field not told stays as it was.
 * An escrow told as none (`null`: none noted here, or the words of this device were replaced on another one) has no word
 * of why it went without the secret either: the messenger drops the two together.
 */
export function applyCopies(s: PqStatus, p: Record<string, unknown>): PqStatus {
  const gen = (v: unknown): number | null | undefined => (v === null ? null : typeof v === 'number' && Number.isFinite(v) ? v : undefined);
  const backup = gen(p.backup_generation);
  const escrow = gen(p.escrow_generation);
  const foreign = foreignSecret(s);
  const predates = (g: number | null | undefined, was: boolean): boolean => {
    if (g === null) return false;
    if (g === undefined || g === 0 || s.generation == null) return was;
    return foreign || g < s.generation;
  };
  return {
    ...s,
    backup_generation: backup === undefined ? s.backup_generation : backup,
    backup_predates: predates(backup, s.backup_predates),
    escrow_generation: escrow === undefined ? s.escrow_generation : escrow,
    escrow_predates: predates(escrow, s.escrow_predates),
    escrow_withheld: escrow === null ? null : s.escrow_withheld,
    copies_forgotten: typeof p.copies_forgotten === 'boolean' ? p.copies_forgotten : s.copies_forgotten,
  };
}

/** The relays that stay silent, as the status names them (no scheme, no trailing slash). */
export function enablingRelays(s: PqStatus | null | undefined): string[] {
  return (s?.enabling_relays ?? []).map((x) => String(x).trim().replace(/^wss?:\/\//, '').replace(/\/$/, '')).filter(Boolean);
}

/** The sentence of the waiting screen and its strip, by what the status says it waits for. */
export function waitKey(s: PqStatus | null | undefined): { key: string; names?: string } {
  const names = enablingRelays(s);
  if (s?.enabling === 'relay_silent' && names.length) return { key: 'msg_pq_enabling_silent', names: names.join(', ') };
  // A device without the protection that cannot ask the servers does not know yet whether the account has it: it turns
  // it on, or is to be confirmed (an account that came by its key offline, QA 2026-12-10 round 3, W-2). Said so; the
  // key of an `unpublished` device works here, and only its record waits.
  if (offlineWait(s)) return { key: 'msg_pq_enabling_offline' };
  if (s?.enabling === 'relays_unreachable' || s?.enabling === 'relay_silent') return { key: 'msg_pq_enabling_relays' };
  return { key: 'msg_pq_enabling_text' };
}

/** A device without the protection waits for servers none of which answers: whether the account has it is not known. */
function offlineWait(s: PqStatus | null | undefined): boolean {
  if (!s || s.state !== 'off') return false;
  return s.enabling === 'relays_unreachable' || (s.enabling === 'relay_silent' && enablingRelays(s).length === 0);
}

/** The title of the waiting screen: «Turning the protection on…» only while the servers answer (W-2). */
export function waitTitle(s: PqStatus | null | undefined): 'msg_pq_enabling_title' | 'msg_pq_enabling_offline_title' {
  return offlineWait(s) ? 'msg_pq_enabling_offline_title' : 'msg_pq_enabling_title';
}

/** «Later» is offered where the wait has no end in sight (or has gone on past ten seconds): nobody is trapped by it. */
export function mayPostponeWait(s: PqStatus | null | undefined, slow: boolean): boolean {
  return !!s?.enabling && (slow || s.enabling === 'relays_unreachable' || s.enabling === 'relay_silent');
}

/** The strip above the chats for a wait the person put off: the protection comes by itself when the servers answer. */
export function waitStrip(s: PqStatus | null | undefined, postponed: string | null): boolean {
  return isStatus(s) && s.state === 'off' && !!s.enabling && postponed === s.enabling;
}

/**
 * The quiet strip of a device whose key works here but is not told to the other devices and contacts yet, for the servers
 * that do not answer (`enabling` while `unpublished`). `waiting` (the servers are being asked) says nothing: it is a moment.
 */
export function unpublishedStrip(s: PqStatus | null | undefined): { key: string; names?: string } | null {
  if (!isStatus(s) || s.state !== 'unpublished') return null;
  if (s.enabling !== 'relay_silent' && s.enabling !== 'relays_unreachable') return null;
  return waitKey(s);
}

/** A key backup may be made only from a secret this device holds: never while it holds none (the backup would carry no key). */
export function mayExport(s: PqStatus | null | undefined): boolean {
  return isStatus(s) && s.holds_secret && s.state !== 'off' && !needsConfirm(s);
}

/** The person may close the screen: this device holds the secret, a copy of it is kept and, for a line, the person said so (`kept`). */
export function mayFinish(s: PqStatus | null, kept = true): boolean {
  return !!s && kept && !needsConfirm(s) && s.state !== 'off' && copyKept(s);
}

/**
 * The step of the copy on the mandatory screen (PqRequired; №1 of the review of 2026-12-12): «Saved» and an open «Done»
 * only on a copy of the secret of now the status counts — and it counts a key backup made here only once the person said
 * it is kept (`messenger_pq_backup_kept`), never when it is made — with nothing on the screen that waits for that word
 * (`waits`: a backup shown and not ticked, words on their card). A screen left before the tick comes back with neither.
 */
export function copyStep(s: PqStatus | null, waits: boolean): { saved: boolean; finishable: boolean } {
  return { saved: !!s && copyKept(s) && !waits, finishable: mayFinish(s, !waits) };
}

/**
 * What still holds «Done» of the screen and its badge «Saved» (F18, D3 of the QA of 2026-12-10): a key backup shown and
 * not ticked as kept (`lineWaiting`), and 12 words on their card — but only until the status says the words in force
 * carry the secret of now: once they do, the check of the three words is passed and the rest of the confirmation (the
 * old words retired, the lock wrapped anew) goes on behind the screen, as the app carries it on by itself.
 */
export function copyWaits(s: PqStatus | null, lineWaiting: boolean, wordsWaiting: boolean): boolean {
  return lineWaiting || (wordsWaiting && !wordsKept(s));
}

/**
 * Whether the screen of the protection may stand over the app now (F1 of the QA of 2026-12-10): one thing at a time.
 * Not over the first start (the wizard makes the copies of a new account itself, and a restored one goes through it
 * first), not over the screen that unpacks the restored chats, not over the backup of a key just made, not while the copy
 * of a new key is owed (the app closed on it before it was said to be kept: the first start is not over for that
 * account, and no copy is «Saved» that nobody confirmed — F1 of the second QA), not over a page of Cloud it sent the
 * person to, not in a call, not behind the lock, not without an identity.
 */
export interface RequiredOpenWhy {
  wizard: boolean;
  unpacking: boolean;
  backupShown: boolean;
  backupOwed: boolean;
  away: boolean;
  inCall: boolean;
  identity: boolean;
  unlocked: boolean;
}

export function requiredOpen(screen: 'wait' | 'confirm' | 'copy' | null, w: RequiredOpenWhy): boolean {
  return !!screen && !w.wizard && !w.unpacking && !w.backupShown && !w.backupOwed && !w.away && !w.inCall && w.identity && w.unlocked;
}

/** The strip above the chats: this device is not confirmed, and the count of waiting messages only with that state. */
export function unconfirmedStrip(s: PqStatus | null): { waiting: number } | null {
  if (!s || !needsConfirm(s)) return null;
  return { waiting: Math.max(0, s.pending || 0) };
}

/** What a mark of a chat or of a group draws: `shown` only; of a group, only a private one. */
export function markShown(mark: PqMark | null | undefined, applies: boolean | undefined = true): boolean {
  return !!mark?.shown && applies !== false;
}

/** A message sealed without the layer, in a chat that is marked: the one a quiet mark is for. */
export function classicalInProtected(seal: string | null | undefined, chatMarked: boolean): boolean {
  return chatMarked && seal === 'classical';
}

/** Where the fresh «ack» of the screen is kept: one per account, on this device. */
export const doneKey = (pubkey: string) => `veydan.pq.required.${pubkey}`;

/** What is stored under `doneKey`: `{"generation": n}`; anything else is not a done screen. */
export function parseDone(raw: string | null | undefined): PqDone | null {
  if (!raw) return null;
  try {
    const v = JSON.parse(raw) as { generation?: unknown };
    return typeof v?.generation === 'number' && Number.isFinite(v.generation) ? { generation: v.generation } : null;
  } catch {
    return null;
  }
}

// A send the relays did not let go (`pq_peer_key_unknown`): what the screen of the chat keeps and when it tells the
// person that a word came (`pq.peer_word`). Pure, so that the rules are tested apart from the page.

/** What a chat watches for after a refusal: whether a send waits for a word, whether one came, how many it has seen. */
export interface WordWatch { waits: boolean; came: boolean; seen: number }

/** A chat is opened: nothing waits, and the words that came before are not news. */
export const watchStart = (seen: number): WordWatch => ({ waits: false, came: false, seen });

/** A send was refused: it waits for a word when the refusal is one that a word lifts. */
export const watchRefused = (w: WordWatch, waits: boolean): WordWatch => ({ ...w, waits, came: false });

/** The count of words that came for this peer (never another's): a word that came while a send waits is the line «can go». */
export function watchHeard(w: WordWatch, heard: number): WordWatch {
  if (heard === w.seen) return w;
  return w.waits ? { waits: false, came: true, seen: heard } : { ...w, seen: heard };
}

/** After a refused edit the mode and the text stay: the second send is an edit again, never a new message. */
export async function editKeeping<M extends { id: string }>(
  current: () => M | null, clear: () => void, id: string, run: () => Promise<unknown>,
): Promise<void> {
  await run();
  if (current()?.id === id) clear();
}

/** After a refused answer the quote comes back with the text (unless the person took another one meanwhile). */
export async function replyKeeping<M>(
  quoted: M | null, current: () => M | null, editing: () => unknown, set: (m: M | null) => void, run: () => Promise<unknown>,
): Promise<void> {
  set(null);
  try {
    await run();
  } catch (e) {
    if (!current() && !editing()) set(quoted);
    throw e;
  }
}

/** Whether the field takes its text back after a refused send: a send that was an edit only while the edit is still on. */
export const restoresText = (textNow: string, wasEditing: boolean, editingNow: boolean): boolean => !textNow && (!wasEditing || editingNow);

/** The text a line of a changed key carries: the timeline draws it as a system line (ChatWindow `systemLine`). */
export const KEY_LINE_TEXT = 'pq_key_changed';

/** The same change read twice (the command and the event) is one. */
export function sameChange(a: PqKeyChange, b: PqKeyChange): boolean {
  return a.from_gen === b.from_gen && a.to_gen === b.to_gen && a.at === b.at;
}

/** A key change as a system message of the chat, for the timeline (never stored, never sent). */
export function keyLine(chatId: string, c: PqKeyChange): MessengerMessage {
  return {
    id: `pq-key:${c.at}:${c.from_gen}:${c.to_gen}`, chat_id: chatId, direction: 'in', status: 'received',
    content_type: 'system', text: KEY_LINE_TEXT, sender_pubkey: '', reply_to: null, created_at: c.at, edited_at: null,
    deleted: false, failure_reason: null, media: null, delivered_at: null, read_at: null, seen_by: [], reactions: [],
  } as MessengerMessage;
}

/**
 * The messages of a chat with the lines of its key changes among them by time (a line after the messages
 * that came at or before it). While older messages are still to be read (`hasMore`), a line older than the
 * oldest one shown waits: it would stand above messages that are not there yet.
 */
export function withKeyLines(chatId: string, messages: MessengerMessage[], changes: PqKeyChange[], hasMore = false): MessengerMessage[] {
  if (!changes.length) return messages;
  const floor = hasMore && messages.length ? messages[0].created_at : -Infinity;
  const lines = changes.filter((c) => Number.isFinite(c.at) && c.at >= floor).sort((a, b) => a.at - b.at).map((c) => keyLine(chatId, c));
  if (!lines.length) return messages;
  const out: MessengerMessage[] = [];
  let i = 0;
  for (const m of messages) {
    while (i < lines.length && lines[i].created_at < m.created_at) out.push(lines[i++]);
    out.push(m);
  }
  while (i < lines.length) out.push(lines[i++]);
  return out;
}

/** Whose key changes a chat shows as lines: the person of a chat of two; never a group (or anything else). */
export function keyLinePeer(chat: { kind: string; peer_pubkey?: string | null }): string {
  return chat.kind === 'dm' && chat.peer_pubkey ? chat.peer_pubkey : '';
}
