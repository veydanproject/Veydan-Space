<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  New 12 words before the trusted people are set up (decision D25, cloud-recovery.md 8.7): the words in force
  carried the secret of the account in their copy, and a share of such words must not go to a person. It says
  so once, on entering the settings of the trusted people, asks the secret of the lock, issues the words
  `for_shares`, shows them and waits for «I wrote them down» (three words typed back); only then the people are
  set up. The secret does not lie under the new words, and the card says it.
-->
<script lang="ts">
  import Actions from '$lib/cloud/Actions.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import RecoveryKeyCard from '$lib/core/lock/RecoveryKeyCard.svelte';
  import { t } from '$lib/core/i18n';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { asCloudError, cloudApi, type CloudError } from '$lib/cloud/api';
  import { asksAnew, recoveryRefusal } from '$lib/cloud/recoveryKey';
  import { noteStale } from '$lib/cloud/social.svelte';
  import type { ReissueStep } from '$lib/cloud/accessWords';

  let { ondone, onback }: { ondone: () => void; onback?: () => void } = $props();

  let step = $state<ReissueStep>('explain');
  let secret = $state('');
  let words = $state('');
  let token = $state('');
  let busy = $state(false);
  /** The three words were checked and the words are being put in force: the card gives way to a line (F18b). */
  let saving = $state(false);
  let error = $state('');
  /** The refusal that only the person's word gets past (the words stand on another device). */
  let elsewhere = $state<CloudError | null>(null);

  const lockOn = $derived(appLock.status.enabled);

  async function issue(anyway = false) {
    if (busy) return;
    busy = true;
    error = '';
    try {
      const shown = await cloudApi.recoveryKeyReissue(lockOn ? secret : null, anyway, null, true);
      words = shown.words;
      token = shown.token;
      noteStale(shown.trustees_stale, (key) => $t(key));
      secret = '';
      elsewhere = null;
      step = 'words';
    } catch (e) {
      const refusal = asCloudError(e);
      if (!anyway && asksAnew(refusal)) elsewhere = refusal;
      error = recoveryRefusal(refusal, (key) => $t(key));
    } finally {
      busy = false;
    }
  }

  /** «I wrote them down», words checked: only now they take the place of the old ones. */
  async function confirm() {
    if (busy) return;
    busy = true;
    saving = true;
    error = '';
    try {
      noteStale((await cloudApi.recoveryKeyConfirm(token))?.trustees_stale, (key) => $t(key));
      words = '';
      token = '';
      step = 'done';
      ondone();
    } catch (e) {
      error = recoveryRefusal(asCloudError(e), (key) => $t(key));
      step = 'explain';
    } finally {
      busy = false;
      saving = false;
    }
  }

  async function cancel() {
    try {
      await cloudApi.recoveryKeyCancel(token || null);
    } catch {}
    words = '';
    token = '';
    step = 'explain';
    onback?.();
  }
</script>

{#if step === 'words' && saving}
  <!-- Checked: the card goes at once, and the words are said to be put in force until that ends (F18b). -->
  <Notice tone="info" wait>{$t('cloud_pq_words_saving')}</Notice>
{:else if step === 'words'}
  <Notice tone="warn">{$t('cloud_shares_reissue_warn')}</Notice>
  <RecoveryKeyCard code={words} ondone={confirm} />
  {#if error}<Notice tone="danger">{error}</Notice>{/if}
  <Actions><button class="btn btn-ghost" type="button" disabled={busy} onclick={cancel}>{$t('common_cancel')}</button></Actions>
{:else}
  <h3>{$t('cloud_shares_reissue_title')}</h3>
  <p class="text">{$t('cloud_shares_reissue_text')}</p>
  <Notice tone="info">{$t('cloud_shares_reissue_secret_note')}</Notice>
  {#if lockOn}
    <div class="form-group">
      <label for="cloud-shares-secret">{$t('cloud_recovery_lock_secret')}</label>
      <input id="cloud-shares-secret" type="password" bind:value={secret} autocomplete="current-password" disabled={busy} />
    </div>
  {/if}
  {#if error}<Notice tone="danger">{error}</Notice>{/if}
  <Actions>
    {#if onback}<button class="btn btn-ghost" type="button" disabled={busy} onclick={onback}>{$t('common_back')}</button>{/if}
    <button class="btn btn-primary" type="button" disabled={busy || (lockOn && !secret)} onclick={() => issue(elsewhere !== null)}>
      {elsewhere ? $t('cloud_recovery_elsewhere_anew') : $t('cloud_shares_reissue_go')}
    </button>
  </Actions>
{/if}

<style>
  h3 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); color: var(--text); }
  .text { margin: 0; font-size: var(--fs-base); color: var(--text-2); line-height: var(--lh-base); }
</style>
