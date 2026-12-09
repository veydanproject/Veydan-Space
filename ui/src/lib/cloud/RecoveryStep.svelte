<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The Recovery Key as the last step of the first start (cloud-recovery.md
  §6): the 12 words are shown here, in the wizard, with the check of three
  of them (RecoveryKeyCard) — not on the page «Account» the person would
  be sent to and back from. The same rules as there: the copy for recovery
  carries the vault of sync, so a device that syncs nowhere gets the vault
  of Veydan Cloud first, and a storage of the person's own that is not
  connected yet is finished in the settings of sync; a lock that is on asks
  its secret. An account still on its way (the free plan is activated in
  the background after the servers are chosen) is waited for. The step is
  passed by, and is not there at all for an identity that cannot have an
  account (none made, or the person's own servers): the wizard goes on.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '$lib/core/Icon.svelte';
  import { t, locale } from '$lib/core/i18n';
  import { joinErrorKey } from '$lib/core/join-error';
  import { appLock } from '$lib/core/lock/store.svelte';
  import RecoveryKeyCard from '$lib/core/lock/RecoveryKeyCard.svelte';
  import type { OnboardingStepProps } from '$lib/core/module';
  import { SYNC_HREF } from '$lib/core/onboarding/setup';
  import { asCloudError, cloudApi, type CloudRecoveryKeyStatus } from '$lib/cloud/api';
  import { dateOf } from '$lib/cloud/account';
  import { ensureAccount } from '$lib/cloud/ensure';
  import { noteStale } from '$lib/cloud/social.svelte';
  import { confirmedWay, issueWords, peopleSilent, recoveryRefusal, waitingLine, wordsAgain, wordsFinal } from '$lib/cloud/recoveryKey';
  import { connectCloudVault, loadVaultState, type VaultState } from '$lib/cloud/vault';
  import Notice from '$lib/core/ui/Notice.svelte';

  let { next, detour }: OnboardingStepProps = $props();

  let ready = $state(false);
  /** The free plan is still being activated: the step waits for the account. */
  let activating = $state(false);
  let status = $state<CloudRecoveryKeyStatus | null>(null);
  let plan = $state<string | null>(null);
  /** The vault of sync of this device, as the copy for recovery needs it. */
  let vault = $state<VaultState>('joined');
  let secret = $state('');
  let busy = $state(false);
  /** The storage does not know a new account yet: the step waits for it and says so. */
  let preparing = $state(false);
  let error = $state('');
  let words = $state<string | null>(null);
  /** Names the words of the card: «Done» confirms these alone. */
  let token = $state<string | null>(null);
  /** The call was refused as «issued on another device»: the form says so and its button is «Issue anew», the person's word the next call carries. */
  let anew = $state(false);

  const lockOn = $derived(appLock.status.enabled);
  const issued = $derived(status?.issued === true);
  /** Words the person confirmed that are not in force yet: the app finishes by itself (`wait`), or it needs the person (`retry`, `anew`). None: `null`. */
  const way = $derived(confirmedWay(status, Date.now() / 1000));
  /** They took the place of the others in the storage: nothing is given up from here. */
  const final = $derived(wordsFinal(status));

  onMount(async () => {
    try {
      let cloud = await cloudApi.status();
      if (!cloud.account) {
        // No account can be here (none made, or the person's own servers): nothing to recover, the wizard goes on.
        if ((cloud.servers ?? (cloud.configured ? 'veydan' : 'none')) !== 'veydan') return next();
        // It is on its way: the proof of work of the free plan takes seconds.
        activating = true;
        await ensureAccount();
        cloud = await cloudApi.status();
        activating = false;
        if (!cloud.account) return next();
      }
      plan = cloud.account.plan;
      [status, vault] = await Promise.all([cloudApi.recoveryStatus(), loadVaultState()]);
      await appLock.refresh();
      ready = true;
    } catch {
      // The cloud does not answer now: the words wait on the page «Account».
      next();
    }
  });

  async function issue() {
    if (busy) return;
    busy = true;
    error = '';
    try {
      if (vault === 'none') {
        await connectCloudVault(plan, { onWait: () => (preparing = true) });
        vault = 'joined';
        preparing = false;
      }
      if (way === 'anew') {
        // Words confirmed that cannot be put in force beside what the storage holds of another device: given up, and issued anew on the person's word.
        await cloudApi.recoveryKeyCancel(null);
        status = await cloudApi.recoveryStatus();
        anew = true;
      }
      // Words that wait are asked for by their token: a form that is behind the app never gets other words in their place.
      const again = wordsAgain(status);
      const result = await issueWords('setup', lockOn ? secret : null, anew, again).catch(async (e) => {
        if (!again || asCloudError(e).code !== 'reissue_not_prepared') throw e;
        // They wait no more (put in force meanwhile, or given up): the form says how the words stand now.
        status = await cloudApi.recoveryStatus();
        return null;
      });
      if (!result) {
        secret = '';
        return;
      }
      if ('anew' in result) {
        anew = true;
        error = recoveryRefusal(result.anew, (key) => $t(key));
        return;
      }
      words = result.shown.words;
      token = result.shown.token;
      noteStale(result.shown.trustees_stale, (key) => $t(key));
      anew = false;
      secret = '';
    } catch (e) {
      // The vault of the account was not joined: the words of the settings of sync.
      const joinKey = joinErrorKey(e);
      error = joinKey ? $t(joinKey) : recoveryRefusal(asCloudError(e), (key) => $t(key));
    } finally {
      busy = false;
      preparing = false;
    }
  }

  /**
   * «Done» of the card: the words are written down and checked. Only now they are in force
   * (`cloud_recovery_key_confirm`, for the words of this card alone); a refusal leaves the card,
   * and «Later» lets the wizard go on — the words wait and are shown again on the page «Account».
   * Words that are not the ones waiting any more, or a lock that changed since they were shown:
   * back to the form, which shows what waits again. A confirmation that could not end yet stays
   * the person's word: the form says how the words stand, as the page «Account» does.
   */
  async function confirm() {
    if (busy || !token) return;
    busy = true;
    error = '';
    try {
      noteStale((await cloudApi.recoveryKeyConfirm(token))?.trustees_stale, (key) => $t(key));
      next();
    } catch (e) {
      const refusal = asCloudError(e);
      status = await cloudApi.recoveryStatus().catch(() => status);
      if (refusal.code === 'reissue_secret_needed' || refusal.code === 'reissue_not_prepared' || status?.words_confirmed || status?.words_prepared === false) {
        words = null;
        token = null;
      }
      error = refusal.code === 'reissue_secret_needed' || status?.words_confirmed ? '' : recoveryRefusal(refusal, (key) => $t(key));
    } finally {
      busy = false;
    }
  }
</script>

{#if !ready}
  <div class="ob-main center" role="status">
    <span class="spinner" aria-hidden="true"></span>
    {#if activating}<p class="ob-text activating">{$t('cloud_activating')}</p>{/if}
  </div>
{:else if words}
  <div class="ob-main">
    <RecoveryKeyCard code={words} ondone={confirm} />
    {#if error}<p class="ob-error" role="alert">{error}</p>{/if}
  </div>
  {#if error}
    <div class="ob-foot">
      <button type="button" class="ob-skip" disabled={busy} onclick={next}>{$t('common_later')}</button>
    </div>
  {/if}
{:else if issued}
  <div class="ob-main">
    <span class="ob-tile"><Icon name="check" size={28} /></span>
    <h1 class="ob-title">{$t('cloud_recovery_key')}</h1>
    <p class="ob-text">
      {status?.escrow_written_at ? $t('cloud_recovery_issued', { date: dateOf(status.escrow_written_at, $locale) }) : $t('cloud_recovery_already')}
    </p>
  </div>
  <div class="ob-foot">
    <button type="button" class="btn btn-primary" onclick={next}>{$t('common_done')}</button>
  </div>
{:else}
  <form class="ob-main" id="cloud-ob-recovery" onsubmit={(e) => { e.preventDefault(); void issue(); }}>
    <span class="ob-tile"><Icon name="key" size={28} /></span>
    <h1 class="ob-title">{$t('cloud_setup_words')}</h1>
    <p class="ob-text">{$t('cloud_recovery_how_text')}</p>
    {#if vault === 'none'}
      <Notice tone="info">{$t('cloud_recovery_turns_sync_on')}</Notice>
    {:else if vault === 'own'}
      <Notice tone="warn">{$t('cloud_recovery_no_vault')}</Notice>
    {/if}
    {#if lockOn && vault !== 'own'}
      <label class="field">
        <span>{$t('cloud_recovery_lock_secret')}</span>
        <input type="password" bind:value={secret} autocomplete="current-password" disabled={busy} />
      </label>
    {/if}
    {#if preparing}<p class="ob-wait wait" role="status"><span class="spinner" aria-hidden="true"></span>{$t('ob_sync_preparing')}</p>{/if}
    <!-- Words confirmed that are not in force yet: whether the app finishes by itself or the person is needed, as on the page «Account». -->
    {#if way}<Notice tone={way === 'wait' ? 'info' : way === 'unsettled' ? 'warn' : 'danger'}>{$t(waitingLine(way, final, peopleSilent(status), status?.words_confirmed_stuck ?? null))}</Notice>{/if}
    {#if error}<p class="ob-error" role="alert">{error}</p>{/if}
    {#if anew}<Notice tone="warn">{$t('cloud_recovery_elsewhere_hint')}</Notice>{/if}
  </form>
  <div class="ob-foot">
    {#if vault === 'own'}
      <button type="button" class="btn btn-primary" onclick={() => detour(SYNC_HREF)}>{$t('ob_sync_setup')}</button>
    {:else}
      <button type="submit" form="cloud-ob-recovery" class="btn btn-primary" disabled={busy || way === 'unsettled' || (lockOn && !secret)}>{anew || way === 'anew' ? $t('cloud_recovery_elsewhere_anew') : $t('cloud_recovery_show_words')}</button>
    {/if}
    <button type="button" class="ob-skip" disabled={busy} onclick={next}>{$t('common_later')}</button>
  </div>
{/if}

<style>
  .field { display: flex; flex-direction: column; gap: 6px; margin-top: var(--sp-4); font-size: var(--fs-sm); }
  .field span { color: var(--text-3); font-size: var(--fs-xs); }
  .field input {
    font: inherit; color: var(--text); min-height: 44px;
    background: var(--surface-2); border: 1px solid var(--border); border-radius: var(--radius-field);
    padding: 8px 10px;
  }
  .field input:focus { outline: none; border-color: var(--accent-border); }
  .wait { margin: var(--sp-4) 0 0; }
  .activating { margin: var(--sp-4) 0 0; }
</style>
