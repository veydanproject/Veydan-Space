// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The restore by the 12 words (internal/cloud-recovery.md §7) outside its
// screen. The restore of an account with a lock closes the lock of this
// device for a moment — the key row of the vault takes the place of its
// own before the words open it — and while it is closed the gate of the
// lock takes the page away; the screen that came back was empty («0 of
// 12», no word of the account restored: QA 2026-12-10, F13). What was
// typed, the step, the refusal and the answer live here for the run of the
// app, and the screen that comes back shows where the restore is.

import { appLock } from '$lib/core/lock/store.svelte';
import { emptySecretState, restoreSecretOf } from '$lib/cloud/restoreSecret';
import {
  asCloudError,
  cloudApi,
  NO_SECRET,
  VAULT_UNREACHABLE,
  type CloudError,
  type CloudRestored,
  type CloudRestorePhase,
} from '$lib/cloud/api';

export class WordsRestore {
  words = $state('');
  /** The account has a lock: its secret is asked (after the look at the copy). */
  needsSecret = $state(false);
  secret = $state(emptySecretState());
  busy = $state(false);
  phase = $state<CloudRestorePhase | null>(null);
  /** The last refusal; its words are the screen's. */
  refusal = $state<CloudError | null>(null);
  /** The last refusal was `vault_unreachable`: the restore without the storage is offered. */
  vaultAway = $state(false);
  restored = $state<CloudRestored | null>(null);
  /**
   * A restore by the 12 words ended on this device in this run: the words in force are the ones it came by, never
   * «issued here» (N3 of the second QA of 2026-12-10). Kept when the screen goes, for the steps that follow it.
   */
  restoredHere = $state(false);

  /**
   * «Далее» / «Восстановить»: the words alone first — the copy is read and
   * says whether the account has a lock; without one the restore goes on
   * at once, with one its secret is asked. Then the restore.
   */
  async next(withoutVault = false): Promise<void> {
    this.refusal = null;
    this.vaultAway = false;
    if (!this.needsSecret) {
      this.busy = true;
      this.phase = 'reading';
      try {
        this.needsSecret = (await cloudApi.restorePeek(this.words.trim())).lock;
      } catch (e) {
        this.fail(e);
        return;
      } finally {
        this.busy = false;
      }
      this.phase = null;
      if (this.needsSecret) return;
    }
    await this.restore(withoutVault);
  }

  private async restore(withoutVault: boolean): Promise<void> {
    const given = this.needsSecret ? restoreSecretOf(this.secret) : NO_SECRET;
    if (!given) return;
    this.busy = true;
    this.phase = 'reading';
    try {
      this.restored = await cloudApi.restoreWithWords(this.words.trim(), given, withoutVault);
      this.restoredHere = true;
      this.words = '';
      this.secret = emptySecretState();
      await appLock.refresh();
    } catch (e) {
      this.fail(e);
    } finally {
      this.busy = false;
    }
  }

  private fail(e: unknown): void {
    const refusal = asCloudError(e);
    // A storage of the user's own out of reach: the account may come without it. Veydan Cloud not reached
    // on the way is not that: nothing is gone, the same words go again.
    this.vaultAway = refusal.code === VAULT_UNREACHABLE;
    // The copy fell behind a change of the lock: the secret is asked now.
    if (refusal.code === 'lock_secret_needed') this.needsSecret = true;
    this.refusal = refusal;
    this.phase = null;
  }

  /** Back to the words: what was typed of the secret goes. */
  back(): void {
    this.needsSecret = false;
    this.secret = emptySecretState();
    this.refusal = null;
    this.vaultAway = false;
  }

  /**
   * The screen goes. Taken away by the gate of the lock, or with a restore
   * under way, everything waits for it to come back; left by the person,
   * the next restore starts anew.
   */
  left(gated: boolean): void {
    if (gated || this.busy) return;
    this.words = '';
    this.needsSecret = false;
    this.secret = emptySecretState();
    this.phase = null;
    this.refusal = null;
    this.vaultAway = false;
    this.restored = null;
  }
}

/** The one restore of this run. */
export const wordsRestore = new WordsRestore();
