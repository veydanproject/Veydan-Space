// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { PqPeerView } from '../api';
import { changeRows, codeState, fingerprint, isSafetyQr, lostWay, quietChanges, SAFETY_QR_PREFIX, wayWords } from './safety';

// The QR of the two pairs of the app's vectors (crates/pq/golden/pq-safety.json, `pairs[].qr`), copied here:
// the messenger UI reads nothing outside ui/src (scripts/boundaries.mjs). The page knows a QR as the app makes it.
const GOLDEN_QR = [
  'veydan:safety:1:1a1a4e784180b8655df3bf855fc7a693fc9d7b4c87778fb0bc4882a14716b2a01a90a294eca4da66f2f07da6c285bd56525e2406a47f0f0d69880fec76d96d27',
  'veydan:safety:1:3b5d4bd32fcb6d0ebe870fc6056063a5ba66d3e2f7f6c7795b7525570f4ca0eab7fa3960d29145b9e725f2f96a95c5491815d486143767e25c73477b038e92aa',
];

const view = (v: Partial<PqPeerView>): PqPeerView => ({ way: 'hybrid', key: null, changes: [], code: null, qr: null, verified_at: null, verified_lost: false, ...v });

describe('the safety code on the page', () => {
  it('tells a check that stands, one a key change made old, and none', () => {
    expect(codeState(view({ verified_at: 5 }))).toBe('verified');
    expect(codeState(view({ verified_at: 5, verified_lost: true }))).toBe('lost');
    expect(codeState(view({ verified_lost: true }))).toBe('lost');
    expect(codeState(view({}))).toBe('unverified');
  });

  it('reads the fingerprint as the first sixteen hex digits in groups of four, upper case', () => {
    expect(fingerprint('9f3c2a7b51e04d68a2c1f7e9b3d5a8c0')).toBe('9F3C 2A7B 51E0 4D68');
    expect(fingerprint('')).toBe('');
  });

  it('knows the QR of a safety code as the app makes it, and nothing else', () => {
    for (const qr of GOLDEN_QR) {
      expect(qr.startsWith(SAFETY_QR_PREFIX)).toBe(true);
      expect(isSafetyQr(qr)).toBe(true);
      expect(isSafetyQr(` ${qr}\n`)).toBe(true);
      expect(isSafetyQr(SAFETY_QR_PREFIX + qr.slice(SAFETY_QR_PREFIX.length).toUpperCase())).toBe(true);
      expect(isSafetyQr(qr.slice(0, -2))).toBe(false);
      expect(isSafetyQr(`${qr}00`)).toBe(false);
      expect(isSafetyQr(qr.replace('veydan:safety:1:', 'veydan:safety:2:'))).toBe(false);
    }
    for (const text of ['', SAFETY_QR_PREFIX, 'nostr:npub1xyz', `${SAFETY_QR_PREFIX}${'z'.repeat(128)}`, 'https://veydan.net/c/abc']) expect(isSafetyQr(text), text).toBe(false);
  });

  it('says «not known yet» without a key and a word of the relays, never «an older version» (№5 of the review of 2026-12-12)', () => {
    expect(wayWords('unknown')).toEqual({ title: 'msg_pq_sec_unknown', hint: 'msg_pq_sec_unknown_sub' });
    expect(wayWords('classical_no_key')).toEqual({ title: 'msg_pq_sec_classical', hint: 'msg_pq_sec_no_key' });
    expect(wayWords('hybrid').title).toBe('msg_pq_sec_hybrid');
    // A way this page does not know is no claim about the person either.
    expect(wayWords('tomorrow').hint).toBe('msg_pq_sec_unknown_sub');
    expect(wayWords(undefined).hint).toBe('msg_pq_sec_unknown_sub');
  });

  it('says on a device to be confirmed that it is not confirmed and what goes, not «standard encryption» (№9, point 1)', () => {
    expect(wayWords('unconfirmed')).toEqual({ title: 'msg_pq_sec_unconfirmed', hint: 'msg_pq_sec_unconfirmed_sub' });
    expect(wayWords('classical_device')).toEqual({ title: 'msg_pq_sec_classical', hint: 'msg_pq_sec_device' });
  });

  it('warns of a check that no longer stands with the way out there is: the code, the confirming, or none yet (№9, point 3)', () => {
    expect(lostWay(view({ verified_lost: true, code: Array(12).fill('00000') }))).toBe('verify');
    expect(lostWay(view({ way: 'unconfirmed', verified_lost: true, code: null }))).toBe('confirm');
    expect(lostWay(view({ way: 'classical_device', verified_lost: true, code: null }))).toBe('wait');
    expect(lostWay(view({ way: 'unconfirmed', verified_lost: false }))).toBeNull();
    expect(lostWay(null)).toBeNull();
  });

  it('leaves out the quiet lines of the changes the warning tells, while it stands (№26)', () => {
    const changes = [{ from_gen: 1, to_gen: 2, at: 100 }, { from_gen: 2, to_gen: 3, at: 300 }, { from_gen: 3, to_gen: 4, at: 400 }];
    // Checked at 200: the change of 100 came before the check and stays a line; those after it are the warning's.
    expect(quietChanges(changes, view({ verified_lost: true, lost_check_at: 200 }))).toEqual([changes[0]]);
    expect(quietChanges(changes, view({ verified_lost: true, lost_check_at: 300 }))).toEqual([changes[0]]);
    // No warning (checked again, taken back, never checked), or an answer without the time: every line.
    expect(quietChanges(changes, view({ verified_lost: false, lost_check_at: 200 }))).toEqual(changes);
    expect(quietChanges(changes, view({ verified_lost: true }))).toEqual(changes);
    expect(quietChanges(changes, null)).toEqual(changes);
  });

  it('draws two key changes of one second as two rows, newest first (№21)', () => {
    const rows = changeRows([{ from_gen: 1, to_gen: 2, at: 50 }, { from_gen: 2, to_gen: 3, at: 50 }, { from_gen: 3, to_gen: 3, at: 50 }, { from_gen: 3, to_gen: 3, at: 50 }]);
    expect(rows.map((r) => r.change.to_gen)).toEqual([3, 3, 3, 2]);
    expect(new Set(rows.map((r) => r.id)).size).toBe(4);
    expect(changeRows([])).toEqual([]);
  });
});
