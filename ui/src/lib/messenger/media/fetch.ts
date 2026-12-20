// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The fetch of an attachment, as a bubble asks for it. The call of the
// runtime answers at once (`MessengerDownloadStart`): the file is here, a
// transfer of it started (or ran already), or the automatic path did not
// start it. A transfer that started is followed by its row's events: its
// progress, its end, its failure (no
// call of the page is held for the length of a download).

import { mediaErrorCode, type MessengerDownloadStart, type MessengerTransferProgress, type TransferStatus } from '../api';

/** What the bubble does next with the answer of its call. */
export type FetchNext =
  | { kind: 'here'; path: string }
  | { kind: 'started' }
  /** The automatic path decided not to fetch it: the bubble asks why (a server only the sender named). */
  | { kind: 'not_started' }
  /** Refused by the call: shown, for a fetch asked for by hand. */
  | { kind: 'refused'; error: unknown }
  /** Refused, with nothing to show: the automatic path's, or a file still gone. */
  | { kind: 'quiet' };

/** Ask the runtime to fetch the file, and say what the bubble does next. */
export async function startFetch(call: () => Promise<MessengerDownloadStart>, manual: boolean): Promise<FetchNext> {
  try {
    const answer = await call();
    if (answer?.path) return { kind: 'here', path: answer.path };
    if (answer?.started) return { kind: 'started' };
    return { kind: 'not_started' };
  } catch (e) {
    // A file that is still gone is no failure to show: the mark stays calm.
    if (!manual || mediaErrorCode(e) === 'err.gone') return { kind: 'quiet' };
    return { kind: 'refused', error: e };
  }
}

const UNDER_WAY: TransferStatus[] = ['queued', 'running', 'waiting_retry'];

/** A download of the file is under way, by its row's last event. */
export function fetching(live: Pick<MessengerTransferProgress, 'direction' | 'status'> | null): boolean {
  return live?.direction === 'down' && UNDER_WAY.includes(live.status);
}

/**
 * What a fetch asked for by hand comes to, by its row. `since` is the last
 * event of the row when it was asked (an earlier failure is not this one's).
 * The reason of its failure, to show as the call's refusal was; '' for an end
 * with nothing to show (done, a pause, a cancel, a file still gone); `null`
 * while nothing new was told or it goes on.
 */
export function handOutcome(
  since: MessengerTransferProgress | null,
  live: MessengerTransferProgress | null,
): string | null {
  if (!live || live === since || live.direction !== 'down') return null;
  switch (live.status) {
    case 'failed':
      return live.failure_reason || 'err.unknown';
    case 'done':
    case 'paused':
    case 'cancelled':
    case 'gone':
      return '';
    default:
      return null;
  }
}
