<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The mandatory screen after the update to 5.3.0 (internal/pq-plan.md D27, D29, D30, D31): protection is on
  for everyone with no switch, and every account deals with this one screen once. The owner's text, then the
  two steps: the other devices (the confirming is on this very screen; a dead device blocks nothing), and a
  copy of the secret — the 12 words of Veydan Cloud, or the backup line without it. The words are issued,
  shown and checked right here, by the component the module Cloud gives through the seam
  (`seams/words.svelte.ts`, row 213 of §11): words of before the protection are issued anew, and «Done» waits
  while words are on their card; the key backup is the way without that module, on the person's choice, or at once
  where new words could not carry the key (trusted people would get their parts without it, rows 276, 277 of §11).
  It is shown by `messenger_pq_status` alone (pq/logic.ts `requiredScreen`), closes when a copy is kept and the
  person says done, and does not come back. A device that lost its secret gets «Confirm this device» in its
  place, which leaves by itself when the status says it holds the secret. A window overlay of the module (as
  ArchiveGate); it steps aside for the pages of the module Cloud it sends the person to (another device is
  confirmed there), and for the lock. One thing at a time (F1 of the QA of 2026-12-10): it waits for the end of the
  first start (the wizard makes the copies of a new account itself), for the screen that unpacks restored chats, and
  for the backup of a key just made (`requiredOpen`). A vault of Veydan Cloud made before 5.3.0 gets one line before
  «Done», without a button: its re-encryption is the last step, made once the other devices are updated; the screen
  knows of the vault only what its module told the messenger (`vault` of the status, `logic.vaultStepLeft`, row 233).
-->
<script lang="ts">
  import { page } from '$app/state';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import type { OverlayProps } from '$lib/core/module';
  import { archiveStore } from '../archive/archiveStore.svelte';
  import { callStore } from '../calls/callStore.svelte';
  import { groupCallStore } from '../calls/groupCallStore.svelte';
  import { messengerStore } from '../store.svelte';
  import { pqStore } from './pqStore.svelte';
  import { copyStep, copyWaits, mayPostponeWait, requiredOpen, vaultStepLeft, waitKey, waitTitle, withheldNote, wordsKept, wordsWithheld } from './logic';
  import { recoveryWords } from '../seams/words.svelte';
  import PqConfirm from './PqConfirm.svelte';
  import PqLine from './PqLine.svelte';

  /** The shell says while the first start is on: the screen waits for its end. */
  let { firstStart = false }: OverlayProps = $props();

  /** The pages of Cloud the buttons lead to: the screen is under them, not over. */
  const away = $derived(page.url.pathname.startsWith('/cloud'));
  const screen = $derived(pqStore.screen);
  const status = $derived(pqStore.status);
  /** A call (ringing or going) is answered above everything: the screen gives way to it and comes back after. */
  const inCall = $derived(!!callStore.call || (!!groupCallStore.call && groupCallStore.call.phase !== 'left'));
  const open = $derived(requiredOpen(screen, {
    wizard: firstStart,
    unpacking: archiveStore.blocking,
    backupShown: !!messengerStore.pendingBackup,
    backupOwed: messengerStore.backupOwed,
    away,
    inCall,
    identity: !!messengerStore.identity,
    unlocked: messengerStore.secretsUnlocked,
  }));
  /** The words of the module that issues them (Cloud), shown on this screen; none in a product without it. */
  const Words = $derived(recoveryWords.component);
  /** With Cloud the 12 words are the copy; the line is the way out when they cannot carry the secret. */
  const withWords = $derived(pqStore.cloud && !!Words);
  let viaLine = $state(false);
  /** A key backup is shown and the person has not said it is kept: «Done» waits for the tick. */
  let lineWaiting = $state(false);
  /** The 12 words are on their card and not confirmed: «Done» waits for them too, until the status says they are in force. */
  let wordsWaiting = $state(false);
  /** The three words were checked and the words are being put in force: no copy is asked for meanwhile (F18b of the second QA). */
  let wordsSaving = $state(false);
  /**
   * New words would carry no protection key either: the trusted people in place would get their parts without it again
   * (rows 276, 277 of §11 of internal/pq-plan.md). Said before any words are issued, and the key backup is the way at once;
   * words already on their card stay there until they are done.
   */
  const barred = $derived(wordsWithheld(status) && !wordsWaiting && !wordsSaving);
  const wordsWay = $derived(withWords && !viaLine && !barred);
  /** What is on the card of the way taken: words left on their card when the person turned to the key backup hold nothing. */
  const waits = $derived(copyWaits(status, !wordsWay && lineWaiting, wordsWay && wordsWaiting));
  /**
   * «Saved» and an open «Done» only on a copy the status counts, and it counts a key backup made here only once the person
   * said it is kept (D3 of the second QA; №1 of the review of 2026-12-12): a screen left before the tick — another device
   * confirmed, a call, the lock, the words — comes back with neither, and the line offers a new backup.
   */
  const step = $derived(copyStep(status, waits));
  const kept = $derived(step.saved);
  const finishable = $derived(step.finishable);
  const withheld = $derived(withheldNote(status));

  /** The wait has gone on past ten seconds: «Later» is offered whatever the wait is for. */
  let slow = $state(false);
  $effect(() => {
    if (screen !== 'wait') {
      slow = false;
      return;
    }
    const timer = setTimeout(() => (slow = true), 10_000);
    return () => clearTimeout(timer);
  });
  const wait = $derived(waitKey(status));

  // Back from a page of Cloud (another device was confirmed there): read what it did.
  $effect(() => {
    if (!away && screen) pqStore.reload().catch(() => {});
  });
  // The screen comes: whether the account has Cloud is read again, so a person with the lock (read behind it, it said
  // no) and one who turned Cloud on since the start are offered the words (R1 of the second QA of 2026-12-10).
  $effect(() => {
    if (open) pqStore.readCloud().catch(() => {});
  });
</script>

{#if open}
  <div class="gate" role="dialog" aria-modal="true" aria-labelledby="pq-required-title">
    <div class="box">
      <span class="tile"><Icon name={screen === 'confirm' ? 'shield-question' : 'shield-check'} size={28} /></span>
      {#if screen === 'wait'}
        <!-- The protection is being turned on: no copy of a key that does not exist yet, nothing to do. -->
        <!-- Without the servers whether the account has the protection is not known: no «Turning it on» then (W-2). -->
        <h1 id="pq-required-title">{$t(waitTitle(status))}</h1>
        <p class="lead" role="status">{$t(wait.key as 'msg_pq_enabling_text', { names: wait.names ?? '' })}</p>
        {#if mayPostponeWait(status, slow)}
          <button class="btn btn-ghost later" onclick={() => pqStore.postponeWait()}>{$t('msg_pq_later')}</button>
        {/if}
      {:else if screen === 'confirm'}
        <h1 id="pq-required-title">{$t('msg_pq_confirm_title')}</h1>
        <p class="lead">{$t('msg_pq_confirm_text')}</p>
        <PqConfirm />
        <button class="btn btn-ghost later" onclick={() => pqStore.postpone()}>{$t('msg_pq_later')}</button>
      {:else}
        <h1 id="pq-required-title">{$t('msg_pq_required_title')}</h1>
        <!-- The owner's text, as he wrote it (D30); without Cloud the copy is the key backup, and the text says so. -->
        <p class="lead">{$t(wordsWay ? 'msg_pq_required_text' : 'msg_pq_required_text_line')}</p>

        <section class="step">
          <div class="step-head">
            <span class="tile small"><Icon name="smartphone" size={16} /></span>
            <b>{$t('msg_pq_step_devices')}</b>
          </div>
          <p>{$t('msg_pq_step_devices_text')}</p>
          <!-- Linking goes over the servers of Veydan only: with the user's own ones the other device takes the key
               backup made below (task 10 of the review of 2026-12-12). -->
          {#if messengerStore.serversMode === 'own'}
            <p>{$t('msg_pq_confirm_other_own')}</p>
          {:else}
            <a class="btn btn-ghost" href="/cloud/add-device">{$t('msg_pq_confirm_other')}</a>
          {/if}
        </section>

        <section class="step">
          <div class="step-head">
            <span class="tile small"><Icon name={wordsWay ? 'file-text' : 'key'} size={16} /></span>
            <b>{wordsWay ? $t('msg_pq_step_words') : $t('msg_pq_step_line')}</b>
            <span class="state" class:ok={kept}>{kept ? $t('msg_pq_saved') : $t('msg_pq_not_saved')}</span>
          </div>
          {#if wordsWay && Words}
            <p>{$t('msg_pq_step_words_text')}</p>
            {#if withheld}<p class="note">{$t(withheld)}</p>{/if}
            <!-- The words right here (D30, row 213): issued, written down, three of them checked; then the status is read again. -->
            <Words kept={wordsKept(status)} onkept={() => pqStore.reload().catch(() => {})} onwait={(w) => (wordsWaiting = w)} onsaving={(s) => (wordsSaving = s)} />
            <!-- The way out while the words are not kept (they cannot carry the secret, or the person would rather): the key backup. -->
            {#if !wordsKept(status) && !wordsSaving}<button class="btn btn-ghost" onclick={() => (viaLine = true)}>{$t('msg_pq_use_line')}</button>{/if}
          {:else}
            <p>{$t('msg_pq_step_line_text')}</p>
            <!-- Why not the words: their parts are with the trusted people, and new ones would be too (rows 276, 277). -->
            {#if withWords && barred && withheld}<p class="note">{$t(withheld)}</p>{/if}
            <PqLine onwait={(w) => (lineWaiting = w)} />
            <!-- Back to the words, for one who chose the key backup and changed their mind (D3 of the second QA); not to
                 words that cannot carry the key. -->
            {#if withWords && !barred}<button class="btn btn-ghost" onclick={() => (viaLine = false)}>{$t('msg_pq_use_words')}</button>{/if}
          {/if}
        </section>

        <!-- A vault of Veydan Cloud made before 5.3.0: its re-encryption is the last step, not now (the other devices are
             updated first, or they stop syncing); the settings remind of it with a button (row 233 of §11). -->
        {#if vaultStepLeft(status)}<p class="last">{$t('msg_pq_step_vault')}</p>{/if}

        <button class="btn btn-primary done" disabled={!finishable} onclick={() => pqStore.finish()}>{$t('common_done')}</button>
        <!-- Words checked and being put in force are no copy still to be saved: their line says where they are. -->
        {#if !finishable && !(wordsWay && wordsSaving)}<p class="hint">{$t('msg_pq_done_hint')}</p>{/if}
      {/if}
    </div>
  </div>
{/if}

<style>
  .gate {
    position: fixed; inset: var(--overlay-inset, 0); border-radius: var(--overlay-radius, 0);
    /* Over the sheets and the archive screen, as nothing of the app is to be used before it. */
    z-index: calc(var(--z-modal) + 2); overflow-y: auto;
    display: flex; align-items: flex-start; justify-content: center;
    padding: calc(var(--sat, 0px) + var(--sp-6)) var(--sp-4) calc(var(--sab, 0px) + var(--sp-6));
    background: var(--bg-image), var(--bg); color: var(--text);
  }
  .box { width: min(100%, 460px); margin: auto 0; display: flex; flex-direction: column; align-items: center; gap: var(--sp-4); text-align: center; }
  .tile {
    display: inline-flex; align-items: center; justify-content: center; width: 56px; height: 56px;
    border-radius: var(--radius-md); background: var(--accent-bg); color: var(--accent-text);
  }
  .tile.small { width: 32px; height: 32px; border-radius: var(--radius-sm); }
  h1 { margin: 0; font-size: var(--fs-xl); font-weight: var(--fw-extrabold); line-height: var(--lh-snug); }
  .lead { margin: 0; font-size: var(--fs-base); color: var(--text-2); line-height: var(--lh-normal); }
  .step {
    width: 100%; display: flex; flex-direction: column; gap: var(--sp-3); text-align: left;
    padding: var(--sp-3) var(--sp-4); border-radius: var(--radius-lg);
    background: var(--surface-2); border: 1px solid var(--border);
  }
  .step p { margin: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .step .note { color: var(--warn-text); }
  .step-head { display: flex; align-items: center; gap: var(--sp-2); }
  .step-head b { flex: 1; font-size: var(--fs-base); font-weight: var(--fw-semibold); }
  .state { font-size: var(--fs-xs); color: var(--warn-text); }
  .state.ok { color: var(--accent-text); }
  .step .btn { text-decoration: none; align-self: flex-start; }
  .later { align-self: center; }
  .done { width: 100%; min-height: 48px; }
  .hint { margin: 0; font-size: var(--fs-xs); color: var(--text-3); }
  .last { margin: 0; font-size: var(--fs-sm); color: var(--text-2); line-height: var(--lh-normal); }
</style>
