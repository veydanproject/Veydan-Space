<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Where the copies of the secret of the account stand (internal/pq-plan.md row 24, D30): the 12 words of Veydan
  Cloud and the backup line, each as `messenger_pq_status` tells it (`escrow_*`, `backup_*`), and the two ways
  to issue them again. A copy that does not carry the secret of now restores the key and not the protection:
  it is said so, and the way to make it anew is one tap away. Shown on a device that holds the secret.
  The copies are the account's, not the device's (F2 of the QA of 2026-12-10): one made on another device of the
  account counts as its card in the sync vault tells it (`*_elsewhere`), and on a device the secret was brought to
  nothing is said to be missing that this device cannot know of (`copyRow` `unknown`): no reissue is offered there.
  Where this device made the secret and knows of no copy (`none`) it says just that, quietly, never «not made»: another
  device's card may come with the next cycles of sync, and a backup of before the protection may be there; the button
  makes a copy, «again» only over one known to be there without the key, and the line on copies of before the
  protection stands only where such a copy is known (F2/D4 of the second QA).
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { pqStore } from './pqStore.svelte';
  import { copyOffer, copyRow, needsConfirm, oldCopyNote, type CopyRow } from './logic';
  import PqLine from './PqLine.svelte';

  const s = $derived(pqStore.status);
  const live = $derived(!!s && !needsConfirm(s) && s.state !== 'off');
  const words = $derived<CopyRow | null>(s ? copyRow(s, 'words') : null);
  const line = $derived<CopyRow | null>(s ? copyRow(s, 'line') : null);
  let making = $state(false);
  // Read anew when shown: what the other devices said of their copies comes with the cycles of sync, not by an event;
  // and whether the account has Cloud, which the row of the words follows (R1 of the second QA of 2026-12-10).
  onMount(() => {
    pqStore.reload().catch(() => {});
    pqStore.readCloud().catch(() => {});
  });

  const TEXT = {
    ok: 'msg_pq_copy_ok',
    ok_elsewhere: 'msg_pq_copy_ok_elsewhere',
    old: 'msg_pq_copy_old',
    withheld: 'msg_pq_copy_withheld',
    none: 'msg_pq_copy_none',
    unknown: 'msg_pq_copy_unknown',
  } as const;
  const kept = (row: CopyRow | null) => row === 'ok' || row === 'ok_elsewhere';
  /** Made again where a copy is known not to carry the protection, made where none is known; never over one this device cannot know of. */
  const wordsOffer = $derived(copyOffer(words, 'words'));
  const lineOffer = $derived(copyOffer(line, 'line'));
  /** The line on copies of before the protection, only where one is known (F2/D4 of the second QA of 2026-12-10). */
  const note = $derived(oldCopyNote([pqStore.cloud ? words : null, line]));
</script>

{#if live}
  <div class="card copies">
    <div class="card-title">{$t('msg_pq_copies_title')}</div>
    {#if note}<p class="muted">{$t('msg_pq_copies_text')}</p>{/if}

    {#if pqStore.cloud && words}
      <div class="row">
        <span class="tile"><Icon name="file-text" size={16} /></span>
        <div class="what"><b>{$t('msg_pq_step_words')}</b><small class:ok={kept(words)} class:quiet={words === 'unknown' || words === 'none'}>{$t(TEXT[words])}</small></div>
        {#if wordsOffer}<a class="btn btn-ghost" href="/cloud">{$t(wordsOffer)}</a>{/if}
      </div>
    {/if}

    {#if line}
      <div class="row">
        <span class="tile"><Icon name="key" size={16} /></span>
        <div class="what"><b>{$t('msg_pq_step_line')}</b><small class:ok={kept(line)} class:quiet={line === 'unknown' || line === 'none'}>{$t(TEXT[line])}</small></div>
        {#if lineOffer && !making}<button class="btn btn-ghost" onclick={() => (making = true)}>{$t(lineOffer)}</button>{/if}
      </div>
      {#if making && !kept(line)}<PqLine onkept={() => (making = false)} />{/if}
    {/if}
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
  .what small.quiet { color: var(--text-2); }
  .row .btn { text-decoration: none; }
</style>
