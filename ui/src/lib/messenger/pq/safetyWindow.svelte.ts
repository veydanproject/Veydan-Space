// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The window of a safety code (SafetyCode.svelte) apart from its page, so that its rule is tested: the window keeps the
// code it showed, and the word «Коды совпадают» is said on that code, never on one that came while the people compared
// (№7 of the review of 2026-12-12: the digits changed under the person and the code of the moment of the tap was
// checked). A code of now that is another one is said in the window and shown only when the person asks for it: then
// they compare again. The messenger refuses a word on a code that is not the code of now (`pq_code_mismatch`); the
// window takes that refusal as the same news, never as «another code». The check by the QR of their screen is the
// messenger's alone: it compares the code it scanned with the code of now.

import { messengerApi, messengerError, type PqPeerView } from '../api';
import { pqCode } from './codes';

/** The code a window shows: its twelve groups, its mark (what the word is said on) and its QR. */
export interface ShownCode {
  groups: string[];
  mark: string | null;
  qr: string | null;
}

export const shownOf = (v: PqPeerView | null | undefined): ShownCode => ({ groups: v?.code ?? [], mark: v?.code_mark ?? null, qr: v?.qr ?? null });

export class SafetyWindow {
  /** The code on the screen: the one of the opening, or the one the person asked to see after it moved. */
  shown = $state<ShownCode>({ groups: [], mark: null, qr: null });
  busy = $state(false);
  error = $state('');
  /** The messenger refused the word: the code shown is not the code of now, and the view of now is still to come. */
  private refused = $state(false);

  /**
   * `peer`: the hex key of the person; `now`: the view of them as the page holds it now (read again on every event
   * that changes it); `reread`: asks the page to read it again.
   */
  constructor(
    private readonly peer: () => string,
    private readonly now: () => PqPeerView | null | undefined,
    private readonly reread: () => void,
  ) {
    this.shown = shownOf(now());
  }

  /** The code of now is not the one shown: the word is not taken, and the window says so. */
  get moved(): boolean {
    return this.refused || (this.now()?.code_mark ?? null) !== this.shown.mark;
  }

  /** There is a code of now to show in place of the one that moved. */
  get renewable(): boolean {
    return this.moved && !!this.now()?.code?.length;
  }

  /** The person asks for the code of now: it is shown, and compared anew. */
  renew() {
    this.shown = shownOf(this.now());
    this.refused = false;
    this.error = '';
  }

  /**
   * «Коды совпадают» (`qr` null), on the code shown, or the QR scanned from their screen. Whether the check was made.
   * A word on a code that moved is not sent at all.
   */
  async verify(qr: string | null): Promise<boolean> {
    if (!qr && this.moved) return false;
    this.busy = true;
    this.error = '';
    try {
      await messengerApi.pq.verify(this.peer(), qr, qr ? null : this.shown.mark);
      return true;
    } catch (e) {
      // The word was on a code that is not the code of now: a key came a moment before the tap.
      if (!qr && pqCode(e) === 'pq_code_mismatch') {
        this.refused = true;
        this.reread();
      } else {
        // A refusal of the command is `{ code, message }` with its word in the message: a sentence of pq/codes.ts.
        this.error = messengerError(e);
      }
      return false;
    } finally {
      this.busy = false;
    }
  }
}
