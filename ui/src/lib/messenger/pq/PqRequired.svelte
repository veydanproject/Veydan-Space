<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The mandatory screen after the update to 5.3.0 (internal/pq-plan.md D27, D29, D30, D31): protection is on
  for everyone with no switch, and every account deals with this one screen once. The owner's text, then the
  two steps: the other devices (the confirming is on this very screen; a dead device blocks nothing), and a
  copy of the secret — the 12 words of Veydan Cloud, or the backup line without it. It is shown by
  `messenger_pq_status` alone (pq/logic.ts `requiredScreen`), closes when a copy is kept and the person says
  done, and does not come back. A device that lost its secret gets «Confirm this device» in its place, which
  leaves by itself when the status says it holds the secret. A window overlay of the module (as ArchiveGate);
  it steps aside for the pages of the module Cloud it sends the person to, and for the lock.
-->
<script lang="ts">
  import { page } from '$app/state';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { callStore } from '../calls/callStore.svelte';
  import { groupCallStore } from '../calls/groupCallStore.svelte';
  import { messengerStore } from '../store.svelte';
  import { pqStore } from './pqStore.svelte';
  import { copyKept, mayFinish, mayPostponeWait, waitKey } from './logic';
  import PqConfirm from './PqConfirm.svelte';
  import PqLine from './PqLine.svelte';

  /** The pages of Cloud the buttons lead to: the screen is under them, not over. */
  const away = $derived(page.url.pathname.startsWith('/cloud'));
  const screen = $derived(pqStore.screen);
  const status = $derived(pqStore.status);
  /** A call (ringing or going) is answered above everything: the screen gives way to it and comes back after. */
  const inCall = $derived(!!callStore.call || (!!groupCallStore.call && groupCallStore.call.phase !== 'left'));
  const open = $derived(!!screen && !away && !inCall && !!messengerStore.identity && messengerStore.secretsUnlocked);
  const kept = $derived(!!status && copyKept(status));
  /** With Cloud the 12 words are the copy; the line is the way out when they cannot carry the secret. */
  let viaLine = $state(false);
  const wordsWay = $derived(pqStore.cloud && !viaLine);
  /** A key backup is shown and the person has not said it is kept: «Done» waits for the tick. */
  let lineWaiting = $state(false);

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

  // Back from a page of Cloud (the words were written there): read what it did.
  $effect(() => {
    if (!away && screen) pqStore.reload().catch(() => {});
  });
</script>

{#if open}
  <div class="gate" role="dialog" aria-modal="true" aria-labelledby="pq-required-title">
    <div class="box">
      <span class="tile"><Icon name={screen === 'confirm' ? 'shield-question' : 'shield-check'} size={28} /></span>
      {#if screen === 'wait'}
        <!-- The protection is being turned on: no copy of a key that does not exist yet, nothing to do. -->
        <h1 id="pq-required-title">{$t('msg_pq_enabling_title')}</h1>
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
        <p class="lead">{$t(pqStore.cloud ? 'msg_pq_required_text' : 'msg_pq_required_text_line')}</p>

        <section class="step">
          <div class="step-head">
            <span class="tile small"><Icon name="smartphone" size={16} /></span>
            <b>{$t('msg_pq_step_devices')}</b>
          </div>
          <p>{$t('msg_pq_step_devices_text')}</p>
          <a class="btn btn-ghost" href="/cloud/add-device">{$t('msg_pq_confirm_other')}</a>
        </section>

        <section class="step">
          <div class="step-head">
            <span class="tile small"><Icon name={wordsWay ? 'file-text' : 'key'} size={16} /></span>
            <b>{wordsWay ? $t('msg_pq_step_words') : $t('msg_pq_step_line')}</b>
            <span class="state" class:ok={kept}>{kept ? $t('msg_pq_saved') : $t('msg_pq_not_saved')}</span>
          </div>
          {#if wordsWay}
            <p>{$t('msg_pq_step_words_text')}</p>
            {#if status?.escrow_withheld}<p class="note">{$t('msg_pq_words_withheld')}</p>{/if}
            <div class="row">
              <a class="btn btn-primary" href="/cloud">{$t('msg_pq_save_words')}</a>
              <button class="btn btn-ghost" onclick={() => (viaLine = true)}>{$t('msg_pq_use_line')}</button>
            </div>
          {:else}
            <p>{$t('msg_pq_step_line_text')}</p>
            <PqLine onwait={(w) => (lineWaiting = w)} />
          {/if}
        </section>

        <button class="btn btn-primary done" disabled={!mayFinish(status, !lineWaiting)} onclick={() => pqStore.finish()}>{$t('common_done')}</button>
        {#if !mayFinish(status, !lineWaiting)}<p class="hint">{$t('msg_pq_done_hint')}</p>{/if}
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
  .row { display: flex; gap: var(--sp-2); flex-wrap: wrap; }
  .step .btn { text-decoration: none; align-self: flex-start; }
  .later { align-self: center; }
  .done { width: 100%; min-height: 48px; }
  .hint { margin: 0; font-size: var(--fs-xs); color: var(--text-3); }
</style>
