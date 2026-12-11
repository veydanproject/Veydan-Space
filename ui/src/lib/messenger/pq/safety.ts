// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the block «Шифрование» of a person says (internal/pq-plan.md 7а): the way of the messages, the state of
// the safety code, the fingerprint as people read it.
import type { PqPeerView } from '../api';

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
