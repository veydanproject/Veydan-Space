// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The 12 words issued and put in force in place (cloud-recovery.md §6): the
// one flow of the step of the first start (RecoveryStep) and of the words on
// the mandatory screen of the protection (PqWords), by the rules of the page
// «Account» (AccessList). The copy for recovery carries the vault of sync, so
// a first setup on a device that syncs nowhere gets the vault of Veydan Cloud
// first; a lock that is on gives its secret; words that wait are asked for by
// their token; a refusal only the person's word gets past («issued on another
// device») turns the button into «Issue anew»; «Done» of the card
// (RecoveryKeyCard) puts the words of the card, and only them, in force.
//
// The vault of the account joined for a first setup (QA 2026-12-10, D1, D2):
// one still locked the old way (`vault_downgraded`, cloud-recovery.md 14.2) is
// joined only on the person's word, asked right here (`downgraded`, `accept`);
// and a lock that is on refuses that join outright (`ERR_JOIN_OWN_LOCK`, the
// rule of crates/lock: the key of this device holds data behind its own lock),
// so it is told before anything is typed (`checkJoin`, `lockBlocks`) and the
// words are not offered here.

import { get } from 'svelte/store';
import { t, type TranslationKey } from '$lib/core/i18n';
import { joinErrorKey } from '$lib/core/join-error';
import { appLock } from '$lib/core/lock/store.svelte';
import { asCloudError, cloudApi, type CloudRecoveryKeyStatus } from '$lib/cloud/api';
import { noteStale } from '$lib/cloud/social.svelte';
import { confirmedWay, issueWords, recoveryRefusal, wordsAgain, wordsFinal } from '$lib/cloud/recoveryKey';
import { connectCloudVault, loadVaultState, type VaultState } from '$lib/cloud/vault';
import { acceptableManifest, acceptCloudVault, cloudVaultExists, VAULT_DOWNGRADED, vaultWord } from '$lib/core/sync/cloud';

const tr = (key: TranslationKey) => get(t)(key);

/** The refusal of a join by the lock of this device, as `joinErrorKey` names it. */
const OWN_LOCK: TranslationKey = 'settings_sync_join_own_lock';

export class WordsFlow {
  status = $state<CloudRecoveryKeyStatus | null>(null);
  /** The vault of sync of this device, as the copy for recovery needs it. */
  vault = $state<VaultState>('joined');
  /** The plan of the account: the vault of Veydan Cloud is made for it. */
  plan: string | null = null;
  /** The secret of the lock, when one is on. */
  secret = $state('');
  busy = $state(false);
  /** The storage does not know a new account yet: the flow waits for it and says so. */
  preparing = $state(false);
  error = $state('');
  words = $state<string | null>(null);
  /** Names the words of the card: «Done» confirms these alone. */
  token = $state<string | null>(null);
  /** The call was refused as «issued on another device»: the form says so and its button is «Issue anew», the person's word the next call carries. */
  anew = $state(false);
  /**
   * The vault of the account refused the join as one locked the old way only (`vault_downgraded`): the manifest the
   * status named, which the person may say is theirs (`accept`). None otherwise, or when the status did not name it.
   */
  downgraded = $state<string | null>(null);
  /**
   * The words cannot be made here: a first setup joins the vault the account has, and the lock that is on refuses
   * that join (its key holds data behind its own lock). Told before anything is typed; the key backup is the way.
   */
  lockBlocks = $state(false);
  /** Words the person confirmed that are not in force yet: the app finishes by itself (`wait`), or it needs the person (`retry`, `anew`). None: `null`. */
  way = $derived(confirmedWay(this.status, Date.now() / 1000));
  /** They took the place of the others in the storage: nothing is given up from here. */
  final = $derived(wordsFinal(this.status));

  /** The status of the words and the vault of sync, read again. */
  async load(): Promise<void> {
    [this.status, this.vault] = await Promise.all([cloudApi.recoveryStatus(), loadVaultState()]);
  }

  /**
   * Whether the words can be made here at all, asked before the person types anything (read the lock first): words
   * set up here on a device that syncs nowhere join the vault the account has, and a lock that is on refuses that
   * join (`ERR_JOIN_OWN_LOCK`) — so with a lock on and a vault in the account, `lockBlocks`. An account without a
   * vault gets one made, which no lock refuses; words issued here, a vault joined, a storage of the person's own or
   * no lock ask nothing. A storage that does not answer says nothing: the join then tells (`issue`).
   */
  async checkJoin(): Promise<void> {
    if (this.status?.issued || this.status?.words_prepared || this.vault !== 'none' || !appLock.status.enabled) {
      this.lockBlocks = false;
      return;
    }
    this.lockBlocks = await cloudVaultExists();
  }

  /**
   * A join refused: by the lock of this device, or as a vault locked the old way (the person is asked), else in words.
   * `error` keeps the sentence of the settings of sync for a screen that says no more (the step of the first start);
   * the mandatory screen says the lock and the vault by its own lines (`pqWordsForm`).
   */
  private async refusedJoin(e: unknown): Promise<void> {
    const joinKey = joinErrorKey(e);
    // With a lock on, the person's word for a vault locked the old way would only reach the refusal of the lock
    // (QA 2026-12-10, D2): that is said instead, as the lock refusing the join outright is.
    if (joinKey === OWN_LOCK || (vaultWord(e)?.code === VAULT_DOWNGRADED && appLock.status.enabled)) {
      this.lockBlocks = true;
      this.downgraded = null;
      this.error = tr(OWN_LOCK);
      return;
    }
    if (vaultWord(e)?.code === VAULT_DOWNGRADED) this.downgraded = await acceptableManifest(e);
    this.error = joinKey ? tr(joinKey) : recoveryRefusal(asCloudError(e), tr);
  }

  /**
   * The person's word that the vault refused as locked the old way only is theirs (`accept_v1` of the manifest the
   * status named, cloud-recovery.md 14.2): joined, and the words go on as `issue('setup')` would have. Another
   * manifest laid there since is asked about again.
   */
  async accept(): Promise<void> {
    const manifest = this.downgraded;
    if (this.busy || !manifest) return;
    this.busy = true;
    this.error = '';
    try {
      await acceptCloudVault(manifest);
      this.vault = 'joined';
      this.downgraded = null;
    } catch (e) {
      this.downgraded = null;
      await this.refusedJoin(e);
      return;
    } finally {
      this.busy = false;
    }
    await this.issue('setup');
  }

  /**
   * Shows the words: the first ones (`setup`) or new ones in place of those in force (`reissue`); words that wait
   * come back by their token. Shown, they wait for `confirmWords`.
   */
  async issue(what: 'setup' | 'reissue'): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.error = '';
    try {
      if (what === 'setup' && this.vault === 'none') {
        // The join of the vault comes first, before the secret of the lock is looked at (the issue checks it): a
        // refusal of the join is said as itself, never as a wrong secret.
        try {
          await connectCloudVault(this.plan, { onWait: () => (this.preparing = true) });
        } catch (e) {
          await this.refusedJoin(e);
          return;
        }
        this.vault = 'joined';
        this.downgraded = null;
        this.preparing = false;
      }
      if (this.way === 'anew') {
        // Words confirmed that cannot be put in force beside what the storage holds of another device: given up, and issued anew on the person's word.
        await cloudApi.recoveryKeyCancel(null);
        this.status = await cloudApi.recoveryStatus();
        this.anew = true;
      }
      // Words that wait are asked for by their token: a form that is behind the app never gets other words in their place.
      const again = wordsAgain(this.status);
      const result = await issueWords(what, appLock.status.enabled ? this.secret : null, this.anew, again).catch(async (e) => {
        if (!again || asCloudError(e).code !== 'reissue_not_prepared') throw e;
        // They wait no more (put in force meanwhile, or given up): the form says how the words stand now.
        this.status = await cloudApi.recoveryStatus();
        return null;
      });
      if (!result) {
        this.secret = '';
        return;
      }
      if ('anew' in result) {
        this.anew = true;
        this.error = recoveryRefusal(result.anew, tr);
        return;
      }
      this.words = result.shown.words;
      this.token = result.shown.token;
      noteStale(result.shown.trustees_stale, tr);
      this.anew = false;
      this.secret = '';
    } catch (e) {
      // A refusal of the storage the issue meets is said in the words of the settings of sync.
      const joinKey = joinErrorKey(e);
      this.error = joinKey ? tr(joinKey) : recoveryRefusal(asCloudError(e), tr);
    } finally {
      this.busy = false;
      this.preparing = false;
    }
  }

  /**
   * «Done» of the card: the words are written down and checked. Only now they are in force
   * (`cloud_recovery_key_confirm`, for the words of this card alone): `true`. A refusal leaves the card;
   * words that are not the ones waiting any more, or a lock that changed since they were shown, go back
   * to the form, which shows what waits again. A confirmation that could not end yet stays the person's
   * word: the form says how the words stand, as the page «Account» does.
   */
  async confirmWords(): Promise<boolean> {
    if (this.busy || !this.token) return false;
    this.busy = true;
    this.error = '';
    try {
      noteStale((await cloudApi.recoveryKeyConfirm(this.token))?.trustees_stale, tr);
      return true;
    } catch (e) {
      const refusal = asCloudError(e);
      this.status = await cloudApi.recoveryStatus().catch(() => this.status);
      const status = this.status;
      if (refusal.code === 'reissue_secret_needed' || refusal.code === 'reissue_not_prepared' || status?.words_confirmed || status?.words_prepared === false) {
        this.words = null;
        this.token = null;
      }
      this.error = refusal.code === 'reissue_secret_needed' || status?.words_confirmed ? '' : recoveryRefusal(refusal, tr);
      return false;
    } finally {
      this.busy = false;
    }
  }
}
