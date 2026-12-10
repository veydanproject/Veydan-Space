<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The 12 words on the mandatory screen of the post-quantum protection (internal/pq-plan.md D30, row 213), in place:
  issued here, shown on the card (RecoveryKeyCard: the words numbered, «I have written them down», three of them typed
  back by number) and put in force by its «Done», by the flow of the first start (WordsFlow) — the person never leaves
  the screen for the page «Account». Words count only when they carry the protection key of now (`kept`, the
  messenger's status): words issued before it (5.2 and earlier, most accounts) are issued anew, the reissue of the page
  «Account» with its warning that the old words work until the new ones are confirmed; words that carry it are only
  said to be kept. A refusal the page knows (the secret of the lock, words issued on another device, the protection
  still unsettled, the storage not ready) is said here in its words. First words on a device that syncs nowhere join
  the vault the account has (QA 2026-12-10, D1, D2): a lock on this device refuses that join, which is said before
  anything is typed (no field, no button: the key backup of the screen is the way); a vault still locked the old way
  is said calmly and joined here on the person's word («It's my vault — connect»), then the words follow. Given to
  the messenger through its seam
  (`$lib/messenger/seams/words`): `onwait` keeps «Done» of the screen shut while words are on the card, `onkept`
  has it read the status again once they are in force.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '$lib/core/Icon.svelte';
  import { t, locale } from '$lib/core/i18n';
  import { appLock } from '$lib/core/lock/store.svelte';
  import RecoveryKeyCard from '$lib/core/lock/RecoveryKeyCard.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import type { RecoveryWordsProps } from '$lib/messenger/seams/words.svelte';
  import { asCloudError, cloudApi } from '$lib/cloud/api';
  import { dateOf } from '$lib/cloud/account';
  import { recoveryRefusal, wordsHereLine } from '$lib/cloud/recoveryKey';
  import { wordsRestore } from '$lib/cloud/restoreFlow.svelte';
  import { pqWordsForm, pqWordsView, pqWordsWhat } from '$lib/cloud/pqWords';
  import { WordsFlow } from '$lib/cloud/wordsFlow.svelte';

  let { kept, onkept, onwait, onsaving }: RecoveryWordsProps = $props();

  const flow = new WordsFlow();
  /** The status could not be read: its sentence, and «Retry». */
  let failed = $state('');
  /** Words were confirmed here: none are offered again while the status of the messenger catches up. */
  let confirmed = $state(false);
  /** Whether the words can be made here is known (`WordsFlow.checkJoin`): the form waits for it, so nothing is typed in vain. */
  let checked = $state(false);
  /** The three words were checked: the words are being put in force, the card is gone (F18b of the second QA). */
  let saving = $state(false);

  const lockOn = $derived(appLock.status.enabled);
  /** What is said of words in force here: issued here (the date), or the ones a restore of this run came by (N3 of the second QA). */
  const here = $derived(wordsHereLine(flow.status, wordsRestore.restoredHere));
  const view = $derived(pqWordsView({ kept, confirmed, shown: !!flow.words, saving, status: checked ? flow.status : null, failed: !!failed }));
  const form = $derived(
    pqWordsForm(flow.status, flow.vault, flow.anew, Date.now() / 1000, { lockBlocks: flow.lockBlocks, downgraded: !!flow.downgraded }),
  );

  // Words on the card and not confirmed: «Done» of the screen waits; gone (confirmed, or the person took the key backup), it may open.
  $effect(() => {
    onwait?.(!!flow.words);
    return () => onwait?.(false);
  });
  $effect(() => {
    onsaving?.(saving);
    return () => onsaving?.(false);
  });

  onMount(() => {
    void load();
  });

  async function load() {
    failed = '';
    try {
      const [, cloud] = await Promise.all([flow.load(), cloudApi.status().catch(() => null), appLock.refresh().catch(() => {})]);
      flow.plan = cloud?.account?.plan ?? cloud?.kept?.plan ?? null;
      await flow.checkJoin();
      checked = true;
    } catch (e) {
      failed = recoveryRefusal(asCloudError(e), (key) => $t(key));
    }
  }

  /** The button of the form: the person's word for a vault locked the old way, or the words. */
  function submit() {
    void (form.accept ? flow.accept() : flow.issue(pqWordsWhat(flow.status)));
  }

  /**
   * «Done» of the card: the three words are right. The card goes at once and the screen says the words are being put
   * in force; once they are, the screen reads whether they carry the protection key now. A refusal brings the card back
   * with its words, or the form.
   */
  async function confirm() {
    if (saving) return;
    saving = true;
    try {
      if (!(await flow.confirmWords())) return;
      confirmed = true;
      flow.words = null;
      flow.token = null;
      onkept();
    } finally {
      saving = false;
    }
    await flow.load().catch(() => {});
  }
</script>

<div class="words">
  {#if view === 'card' && flow.words}
    <RecoveryKeyCard code={flow.words} ondone={confirm} />
    {#if flow.error}<Notice tone="danger">{flow.error}</Notice>{/if}
  {:else if view === 'saving'}
    <p class="wait" role="status"><span class="spinner" aria-hidden="true"></span>{$t('cloud_pq_words_saving')}</p>
  {:else if view === 'kept'}
    {#if flow.status || failed}
      <p class="kept">
        <Icon name="check" size={16} />
        <span>{here.date ? $t(here.key, { date: dateOf(here.date, $locale) }) : $t(here.key)}</span>
      </p>
    {/if}
  {:else if view === 'loading'}
    <p class="wait" role="status"><span class="spinner" aria-hidden="true"></span></p>
  {:else if view === 'failed'}
    <Notice tone="danger">{failed}
      {#snippet action()}<button class="btn btn-ghost btn-sm" type="button" onclick={load}>{$t('common_retry')}</button>{/snippet}
    </Notice>
  {:else}
    <form class="form" onsubmit={(e) => { e.preventDefault(); submit(); }}>
      {#each form.lines as line (line.key)}<Notice tone={line.tone}>{$t(line.key)}</Notice>{/each}
      {#if lockOn && form.secret}
        <label class="field">
          <span>{$t('cloud_recovery_lock_secret')}</span>
          <input type="password" bind:value={flow.secret} autocomplete="current-password" disabled={flow.busy} />
        </label>
      {/if}
      {#if flow.preparing}<p class="wait" role="status"><span class="spinner" aria-hidden="true"></span>{$t('ob_sync_preparing')}</p>{/if}
      <!-- A vault locked the old way, and a lock that refuses the join, are said by the lines of the form: not again as a refusal. -->
      {#if flow.error && !form.accept && !flow.lockBlocks}<Notice tone="danger">{flow.error}</Notice>{/if}
      {#each form.after as line (line.key)}<Notice tone={line.tone}>{$t(line.key)}</Notice>{/each}
      {#if form.button}
        <button type="submit" class="btn btn-primary" disabled={flow.busy || flow.way === 'unsettled' || (lockOn && !flow.secret)}>{$t(form.button)}</button>
      {/if}
    </form>
  {/if}
</div>

<style>
  .words, .form { display: flex; flex-direction: column; gap: var(--sp-3); }
  .form .btn { align-self: flex-start; }
  .kept { display: flex; align-items: center; gap: var(--sp-2); margin: 0; font-size: var(--fs-sm); color: var(--accent-text); }
  .wait { display: flex; align-items: center; gap: var(--sp-2); margin: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .field { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-sm); }
  .field span { color: var(--text-2); font-size: var(--fs-sm); font-weight: var(--fw-bold); }
  .field input {
    font: inherit; color: var(--text); background: var(--surface-3); border: 1px solid var(--border);
    border-radius: var(--radius); min-height: 44px; padding: 0 var(--sp-3);
  }
  .field input:focus { outline: none; border-color: var(--accent-border); }
</style>
