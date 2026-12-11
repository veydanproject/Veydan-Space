// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { PqPeerView } from '../api';
import { codeState, fingerprint, isSafetyQr, SAFETY_QR_PREFIX } from './safety';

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
});
