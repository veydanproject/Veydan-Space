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
  import { appLock } from '$lib/core/lock/store.svelte';
  import RecoveryKeyCard from '$lib/core/lock/RecoveryKeyCard.svelte';
  import type { OnboardingStepProps } from '$lib/core/module';
  import { SYNC_HREF } from '$lib/core/onboarding/setup';
  import { cloudApi } from '$lib/cloud/api';
  import { dateOf } from '$lib/cloud/account';
  import { ensureAccount } from '$lib/cloud/ensure';
  import { peopleSilent, waitingLine, wordsHereLine } from '$lib/cloud/recoveryKey';
  import { wordsRestore } from '$lib/cloud/restoreFlow.svelte';
  import { WordsFlow } from '$lib/cloud/wordsFlow.svelte';
  import { JoinFirst } from '$lib/cloud/joinFirst.svelte';
  import { CONFIRM_THIS_HREF } from '$lib/core/sync/devices';
  import Notice from '$lib/core/ui/Notice.svelte';

  let { next, detour }: OnboardingStepProps = $props();

  let ready = $state(false);
  /** The free plan is still being activated: the step waits for the account. */
  let activating = $state(false);
  /** The words, issued and put in force here (the flow the mandatory screen of the protection shares). */
  const flow = new WordsFlow();
  /** The vault of the account is there and this device is not in it: it joins first (F9). */
  const first = new JoinFirst();
  /**
   * The three words were checked and the words are being put in force (seconds: the escrow, the old words, the lock):
   * the card gives way to a line that says so, as on the screen of the protection, and the wizard goes on once they
   * are (QA 2026-12-10 round 3, F18b: the card stood still with its «Done» for about seven seconds).
   */
  let saving = $state(false);

  const lockOn = $derived(appLock.status.enabled);
  const status = $derived(flow.status);
  const issued = $derived(status?.issued === true);
  const vault = $derived(flow.vault);
  const way = $derived(flow.way);
  const final = $derived(flow.final);
  /** What is said of words in force here: issued here (the date), or the ones a restore of this run came by (N3). */
  const here = $derived(wordsHereLine(status, wordsRestore.restoredHere));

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
      flow.plan = cloud.account.plan;
      await flow.load();
      await first.look(flow.vault);
      await appLock.refresh();
      ready = true;
    } catch {
      // The cloud does not answer now: the words wait on the page «Account».
      next();
    }
  });

  /**
   * «Done» of the card: the words are written down and checked, and in force now (`WordsFlow.confirmWords`):
   * the wizard goes on. A refusal leaves the card, and «Later» lets the wizard go on — the words wait
   * and are shown again on the page «Account».
   */
  async function confirm() {
    if (saving) return;
    saving = true;
    // In force: the wizard goes on, the line stays until it does. Refused: the card comes back with its words.
    if (await flow.confirmWords()) next();
    else saving = false;
  }

  /** «Connect this device»: into the vault of the account, then the words are offered as on any device in it. */
  async function join() {
    if (await first.join(flow.plan, (key) => $t(key))) flow.vault = 'joined';
  }
</script>

{#if !ready}
  <div class="ob-main center" role="status">
    <span class="spinner" aria-hidden="true"></span>
    {#if activating}<p class="ob-text activating">{$t('cloud_activating')}</p>{/if}
  </div>
{:else if saving}
  <div class="ob-main center" role="status">
    <span class="spinner" aria-hidden="true"></span>
    <p class="ob-text activating">{$t('cloud_pq_words_saving')}</p>
  </div>
{:else if flow.words}
  <div class="ob-main">
    <RecoveryKeyCard code={flow.words} ondone={confirm} />
    {#if flow.error}<p class="ob-error" role="alert">{flow.error}</p>{/if}
  </div>
  {#if flow.error}
    <div class="ob-foot">
      <button type="button" class="ob-skip" disabled={flow.busy} onclick={next}>{$t('common_later')}</button>
    </div>
  {/if}
{:else if issued}
  <div class="ob-main">
    <span class="ob-tile"><Icon name="check" size={28} /></span>
    <h1 class="ob-title">{$t('cloud_recovery_key')}</h1>
    <p class="ob-text">{here.date ? $t(here.key, { date: dateOf(here.date, $locale) }) : $t(here.key)}</p>
  </div>
  <div class="ob-foot">
    <button type="button" class="btn btn-primary" onclick={next}>{$t('common_done')}</button>
  </div>
{:else if first.needed}
  <!-- The vault of the account is there: this device joins it before any words; one to be confirmed is confirmed first (F9). -->
  <div class="ob-main">
    <span class="ob-tile"><Icon name="key" size={28} /></span>
    <h1 class="ob-title">{$t('cloud_setup_words')}</h1>
    <p class="ob-text">{$t('cloud_recovery_how_text')}</p>
    <Notice tone="info">{$t('cloud_recovery_vault_found')}</Notice>
    {#if first.busy}<p class="ob-wait wait" role="status"><span class="spinner" aria-hidden="true"></span>{$t('ob_sync_preparing')}</p>{/if}
    {#if first.error}<p class="ob-error" role="alert">{first.error}</p>{/if}
  </div>
  <div class="ob-foot">
    {#if first.unconfirmed}
      <button type="button" class="btn btn-primary" onclick={() => detour(CONFIRM_THIS_HREF)}>{$t('cloud_link_confirm_title')}</button>
    {:else}
      <button type="button" class="btn btn-primary" disabled={first.busy} onclick={join}>{$t('ob_sync_connect')}</button>
    {/if}
    <button type="button" class="ob-skip" disabled={first.busy} onclick={next}>{$t('common_later')}</button>
  </div>
{:else}
  <!-- A vault locked the old way is the person's to accept here (QA 2026-12-10, D1): «It's my vault — connect», then the words. -->
  <form class="ob-main" id="cloud-ob-recovery" onsubmit={(e) => { e.preventDefault(); void (flow.downgraded ? flow.accept() : flow.issue('setup')); }}>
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
        <input type="password" bind:value={flow.secret} autocomplete="current-password" disabled={flow.busy} />
      </label>
    {/if}
    {#if flow.preparing}<p class="ob-wait wait" role="status"><span class="spinner" aria-hidden="true"></span>{$t('ob_sync_preparing')}</p>{/if}
    <!-- Words confirmed that are not in force yet: whether the app finishes by itself or the person is needed, as on the page «Account». -->
    {#if way}<Notice tone={way === 'wait' ? 'info' : way === 'unsettled' ? 'warn' : 'danger'}>{$t(waitingLine(way, final, peopleSilent(status), status?.words_confirmed_stuck ?? null))}</Notice>{/if}
    {#if flow.downgraded}
      <Notice tone="info">{flow.error}</Notice>
      <Notice tone="info">{$t('settings_sync_accept_v1_hint')}</Notice>
    {:else if flow.error}<p class="ob-error" role="alert">{flow.error}</p>{/if}
    {#if flow.anew}<Notice tone="warn">{$t('cloud_recovery_elsewhere_hint')}</Notice>{/if}
  </form>
  <div class="ob-foot">
    {#if vault === 'own'}
      <button type="button" class="btn btn-primary" onclick={() => detour(SYNC_HREF)}>{$t('ob_sync_setup')}</button>
    {:else}
      <button type="submit" form="cloud-ob-recovery" class="btn btn-primary" disabled={flow.busy || way === 'unsettled' || (lockOn && !flow.secret)}>{flow.downgraded ? $t('settings_sync_accept_v1') : flow.anew || way === 'anew' ? $t('cloud_recovery_elsewhere_anew') : $t('cloud_recovery_show_words')}</button>
    {/if}
    <button type="button" class="ob-skip" disabled={flow.busy} onclick={next}>{$t('common_later')}</button>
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
