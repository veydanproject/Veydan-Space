// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the block «Шифрование» of a person says (internal/pq-plan.md 7а): the way of the messages, the state of
// the safety code, the fingerprint as people read it.
import type { PqKeyChange, PqPeerView } from '../api';

/** The state of the safety code: checked and still standing, checked before a key changed, or not checked. */
export type CodeState = 'verified' | 'lost' | 'unverified';

export function codeState(v: PqPeerView): CodeState {
  if (v.verified_at && !v.verified_lost) return 'verified';
  return v.verified_lost ? 'lost' : 'unverified';
}

/** The fingerprint as people read it: the first 16 hex digits of the key mark, in groups of four. */
export function fingerprint(mark: string): string {
  return (mark.slice(0, 16).toUpperCase().match(/.{1,4}/g) ?? []).join(' ');
}

/** The prefix of the QR of a safety code (`veydan:safety:1:<hex>`): a scan of anything else is not a code. */
export const SAFETY_QR_PREFIX = 'veydan:safety:1:';

/** As the app tells it (`SafetyCode::is_qr`): the prefix and 128 hex digits, spaces around them aside. */
export function isSafetyQr(text: string): boolean {
  return /^veydan:safety:1:[0-9a-fA-F]{128}$/.test(text.trim());
}

/** The words of the line of the way: its title and why (the block «Шифрование»). */
export interface WayWords { title: string; hint: string }

/**
 * What the line of the way says. Without a key of the person and without a word of the relays it is «not known yet»,
 * never «no key: an older version» (№5 of the review of 2026-12-12); on a device to be confirmed it says so and what
 * goes, never «standard encryption» (№9, the owner's words of 2026-12-12). A way this page does not know reads as not
 * known.
 */
export function wayWords(way: PqPeerView['way'] | string | null | undefined): WayWords {
  switch (way) {
    case 'hybrid': return { title: 'msg_pq_sec_hybrid', hint: 'msg_pq_sec_hybrid_sub' };
    case 'unconfirmed': return { title: 'msg_pq_sec_unconfirmed', hint: 'msg_pq_sec_unconfirmed_sub' };
    case 'classical_no_key': return { title: 'msg_pq_sec_classical', hint: 'msg_pq_sec_no_key' };
    case 'classical_last': return { title: 'msg_pq_sec_classical', hint: 'msg_pq_sec_last_classical' };
    case 'classical_device': return { title: 'msg_pq_sec_classical', hint: 'msg_pq_sec_device' };
    default: return { title: 'msg_pq_sec_unknown', hint: 'msg_pq_sec_unknown_sub' };
  }
}

/**
 * What the warning of a check that no longer stands offers (the strip of the chat, the block «Шифрование»): to check
 * the code of now where there is one (`verify`); to confirm this device where it is to be confirmed and so shows no
 * code (`confirm`, №9 of the review of 2026-12-12, point 3); nothing on a device whose protection is not ready yet
 * (`wait`). Null: no warning.
 */
export function lostWay(v: PqPeerView | null | undefined): 'verify' | 'confirm' | 'wait' | null {
  if (!v?.verified_lost) return null;
  if (v.code?.length) return 'verify';
  return v.way === 'unconfirmed' ? 'confirm' : 'wait';
}

/**
 * The changes of the key of a person that the chat shows as quiet lines. While the warning of a check that no longer
 * stands is up, not those after that check: the warning says it in their place (internal/pq-plan.md 7а; №26 of the
 * review of 2026-12-12). Once it goes (checked again, or the check taken back), they are history and come back.
 */
export function quietChanges(changes: PqKeyChange[], v: PqPeerView | null | undefined): PqKeyChange[] {
  const since = v?.verified_lost ? v.lost_check_at : null;
  return typeof since === 'number' && Number.isFinite(since) ? changes.filter((c) => c.at < since) : changes;
}

/**
 * The rows of the list of key changes, newest first, each with a key of its own: two changes in one second are two
 * rows (№21 of the review of 2026-12-12: keyed by the second alone the list did not draw, and on a phone the whole
 * screen gave way to an error). The generations and the time name a row; the same three twice get a count.
 */
export function changeRows(changes: PqKeyChange[]): { id: string; change: PqKeyChange }[] {
  const seen = new Map<string, number>();
  return [...changes].reverse().map((change) => {
    const base = `${change.at}:${change.from_gen}:${change.to_gen}`;
    const n = seen.get(base) ?? 0;
    seen.set(base, n + 1);
    return { id: n ? `${base}#${n}` : base, change };
  });
}
