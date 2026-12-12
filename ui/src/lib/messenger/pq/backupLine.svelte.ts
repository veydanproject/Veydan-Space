// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// One key backup on a screen, from its making to the person's word that it is kept (№1 and №2 of the review of
// 2026-12-12): the mandatory screen and the card of the copies (PqLine), and «Export backup» of the card of the account
// (IdentityCard). Making it notes nothing; the tick «I have saved it» tells the messenger by the generation and the mark
// the making named (`pqStore.keepLine`), and only then is it a copy. A line the messenger no longer takes (the key changed
// since) leaves the screen, and a new one is made; a line left on a screen without the tick is said to be lost.

import type { PqBackupMade } from '../api';
import { pqCode } from './codes';
import { pqStore } from './pqStore.svelte';

export class BackupLine {
  /** The backup made, shown until the screen goes; none before. */
  made = $state<PqBackupMade | null>(null);
  /** The person said it is kept, and the messenger took the word. */
  kept = $state(false);
  busy = $state(false);
  /** What the last step failed with, as thrown: the screen words it (`pqFlowRefusal`). */
  failure = $state<unknown>(null);

  /** A line is on the screen and not yet said to be kept: it is no copy, and the screen waits for the word. */
  get waiting(): boolean {
    return !!this.made && !this.kept;
  }

  /** Makes the backup under `password`; `false` with `failure` when it was not made. */
  async make(password: string): Promise<boolean> {
    this.failure = null;
    this.busy = true;
    try {
      this.made = await pqStore.makeLine(password);
      this.kept = false;
      return true;
    } catch (e) {
      this.failure = e;
      return false;
    } finally {
      this.busy = false;
    }
  }

  /**
   * The tick: the backup on the screen is kept. `false` with `failure` when the messenger did not take the word; a backup
   * of a key that changed since (`pq_backup_stale`) is taken off the screen.
   */
  async keep(): Promise<boolean> {
    const made = this.made;
    if (!made || this.busy) return this.kept;
    if (this.kept) return true;
    this.failure = null;
    this.busy = true;
    try {
      await pqStore.keepLine(made);
      this.kept = true;
      return true;
    } catch (e) {
      this.failure = e;
      if (pqCode(e) === 'pq_backup_stale') this.made = null;
      return false;
    } finally {
      this.busy = false;
    }
  }

  /** The screen of the line goes: a line shown and never said to be kept is lost, and the next screen says so. */
  leave(): void {
    if (this.waiting) pqStore.lineUnkept = true;
  }

  /** Back to nothing made (the panel closed): what was shown and not kept is left as `leave` says. */
  reset(): void {
    this.leave();
    this.made = null;
    this.kept = false;
    this.failure = null;
  }
}
