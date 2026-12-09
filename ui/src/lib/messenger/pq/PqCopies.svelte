<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Where the copies of the secret of the account stand (internal/pq-plan.md row 24, D30): the 12 words of Veydan
  Cloud and the backup line, each as `messenger_pq_status` tells it (`escrow_*`, `backup_*`), and the two ways
  to issue them again. A copy that does not carry the secret of now restores the key and not the protection:
  it is said so, and the way to make it anew is one tap away. Shown on a device that holds the secret.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { pqStore } from './pqStore.svelte';
  import { needsConfirm } from './logic';
  import PqLine from './PqLine.svelte';

  const s = $derived(pqStore.status);
  const live = $derived(!!s && !needsConfirm(s) && s.state !== 'off');
  const wordsOk = $derived(!!s && (s.escrow_generation ?? 0) > 0 && !s.escrow_predates);
  const lineOk = $derived(!!s && (s.backup_generation ?? 0) > 0 && !s.backup_predates);
  let making = $state(false);

  const wordsState = $derived(
    wordsOk ? 'msg_pq_copy_ok'
    : s?.escrow_withheld ? 'msg_pq_copy_withheld'
    : s?.escrow_predates ? 'msg_pq_copy_old'
    : 'msg_pq_copy_none',
  );
  const lineState = $derived(lineOk ? 'msg_pq_copy_ok' : s?.backup_predates ? 'msg_pq_copy_old' : 'msg_pq_copy_none');
</script>

{#if live}
  <div class="card copies">
    <div class="card-title">{$t('msg_pq_copies_title')}</div>
    <p class="muted">{$t('msg_pq_copies_text')}</p>

    {#if pqStore.cloud}
      <div class="row">
        <span class="tile"><Icon name="file-text" size={16} /></span>
        <div class="what"><b>{$t('msg_pq_step_words')}</b><small class:ok={wordsOk}>{$t(wordsState)}</small></div>
        {#if !wordsOk}<a class="btn btn-ghost" href="/cloud">{$t('msg_pq_reissue_words')}</a>{/if}
      </div>
    {/if}

    <div class="row">
      <span class="tile"><Icon name="key" size={16} /></span>
      <div class="what"><b>{$t('msg_pq_step_line')}</b><small class:ok={lineOk}>{$t(lineState)}</small></div>
      {#if !lineOk && !making}<button class="btn btn-ghost" onclick={() => (making = true)}>{$t('msg_pq_reissue_line')}</button>{/if}
    </div>
    {#if making && !lineOk}<PqLine onkept={() => (making = false)} />{/if}
  </div>
{/if}

<style>
  .card.copies { display: flex; flex-direction: column; gap: var(--sp-3); }
  .muted { margin: 0; color: var(--text-2); font-size: var(--fs-sm); }
  .row { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; }
  .tile {
    flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center; width: 32px; height: 32px;
    border-radius: var(--radius-sm); background: var(--accent-bg); color: var(--accent-text);
  }
  .what { flex: 1 1 12rem; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .what b { font-size: var(--fs-base); font-weight: var(--fw-semibold); }
  .what small { font-size: var(--fs-sm); color: var(--warn-text); }
  .what small.ok { color: var(--accent-text); }
  .row .btn { text-decoration: none; }
</style>
