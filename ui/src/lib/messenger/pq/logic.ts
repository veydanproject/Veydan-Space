// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// When the screens of the post-quantum protection show and when they are done, decided from
// `messenger_pq_status` alone (internal/pq-plan.md, D27, D30, D31, rows 24, 129).

import type { MessengerMessage, PqKeyChange, PqMark, PqStatus } from '../api';

/** A copy of the secret of now is kept outside this device: the backup line or the 12 words carry it. */
export function copyKept(s: PqStatus): boolean {
  const line = (s.backup_generation ?? 0) > 0 && !s.backup_predates;
  const words = (s.escrow_generation ?? 0) > 0 && !s.escrow_predates;
  return line || words;
}

/**
 * What a sign-out and a reset of the lock say of the protection key (D19, row 24): it leaves this device with the
 * key, and a copy of it is kept (`kept`: the 12 words or a key backup carry the secret of now) or not (`none`).
 * Nothing where this device holds no secret, or while the status is not read.
 */
export function goneCopy(s: PqStatus | null | undefined): 'kept' | 'none' | null {
  if (!isStatus(s) || !s.holds_secret) return null;
  return copyKept(s) ? 'kept' : 'none';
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
  // so what was done before covers nothing. Both marks missing after «Done» ask again, whatever the done flag says.
  if (copiesForgotten(s) && !!done) return 'copy';
  if (hints.origin === 'link' || hints.origin === 'words' || hints.origin === 'backup') return null;
  return isDone(s, done) ? null : 'copy';
}

/** Neither a key backup nor the 12 words known to this device: «none known» both (`null`; 0 is «without the secret»). */
export function copiesForgotten(s: PqStatus): boolean {
  return s.backup_generation == null && s.escrow_generation == null;
}

/**
 * What `pq.copies` (`{backup_generation, escrow_generation}`) tells, put into the status without reading it whole: a copy
 * of a generation not below the secret of now no longer «predates» it. A generation not told stays as it was.
 */
export function applyCopies(s: PqStatus, p: Record<string, unknown>): PqStatus {
  const gen = (v: unknown): number | null | undefined => (v === null ? null : typeof v === 'number' && Number.isFinite(v) ? v : undefined);
  const backup = gen(p.backup_generation);
  const escrow = gen(p.escrow_generation);
  const predates = (g: number | null | undefined, was: boolean): boolean => {
    if (g === null) return false;
    if (g === undefined || g === 0 || s.generation == null) return was;
    return g < s.generation;
  };
  return {
    ...s,
    backup_generation: backup === undefined ? s.backup_generation : backup,
    backup_predates: predates(backup, s.backup_predates),
    escrow_generation: escrow === undefined ? s.escrow_generation : escrow,
    escrow_predates: predates(escrow, s.escrow_predates),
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
  if (s?.enabling === 'relays_unreachable' || s?.enabling === 'relay_silent') return { key: 'msg_pq_enabling_relays' };
  return { key: 'msg_pq_enabling_text' };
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
