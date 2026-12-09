<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Удалить старое хранилище всё равно» (cloud-recovery.md 14.13, decision D36): the word of the person that
  deletes the old vault though a device says it still has it or something was written there after the switch.
  It says what may be lost for good and which devices hold the old vault, with their dates, and sends
  `readAt` of the reading it showed. When the old vault changed meanwhile (`anew_delete_stale`) the screen
  reads the status again, shows the new list and asks again: the word is about what was shown.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { t, locale } from '$lib/core/i18n';
  import { cloudApi, type CloudVaultStatus } from '$lib/cloud/api';
  import { api, type StorageDevice } from '$lib/core/api';
  import { deleteOldAnyway } from '$lib/cloud/anewActions';
  import { dateOf } from '$lib/cloud/account';
  import { markLabel, refusalText, type DeleteOldView } from '$lib/cloud/vaultWords';

  let {
    open = $bindable(false),
    view,
    onstatus,
  }: {
    open?: boolean;
    /** What the status showed: the reading the word is about. */
    view: DeleteOldView | null;
    /** The status the command or a new look answered: the card draws from it. */
    onstatus: (s: CloudVaultStatus) => void;
  } = $props();

  let shown = $state<DeleteOldView | null>(null);
  let understood = $state(false);
  let busy = $state(false);
  let error = $state('');
  let refreshed = $state(false);
  let known = $state<StorageDevice[] | null>(null);

  // Only the opening takes the reading of the card: a new status after a stale word changes `view` while the
  // dialog is open, and that must neither close the notice nor take back what the person is asked again.
  $effect(() => {
    if (open) {
      untrack(() => {
        shown = view;
        understood = false;
        error = '';
        refreshed = false;
        known = null;
      });
      api.sync.status().then((s) => { known = s.storage_devices ?? null; }).catch(() => {});
    }
  });

  async function go() {
    if (!shown || !understood || busy) return;
    busy = true;
    error = '';
    const result = await deleteOldAnyway(shown);
    busy = false;
    if (result.kind === 'done') {
      onstatus(result.status);
      open = false;
    } else if (result.kind === 'stale') {
      // The old vault changed while the person looked: the new list, and the word is asked again.
      onstatus(result.status);
      shown = result.view;
      understood = false;
      refreshed = true;
      if (!shown) open = false;
    } else {
      error = refusalText(result.error, (k) => $t(k));
      if (result.gone) {
        try { onstatus(await cloudApi.vaultStatus()); } catch {}
      }
    }
  }
</script>

<Dialog bind:open title={$t('cloud_del_title')} closable={false}>
  {#if shown}
    <div class="body">
      {#if refreshed}<Notice tone="warn">{$t('cloud_del_stale')}</Notice>{/if}

      {#if shown.marks.length > 0}
        <div class="block">
          <strong>{$t('cloud_del_marks')}</strong>
          <ul>
            {#each shown.marks as m (m.device)}
              {@const who = markLabel(m, known)}
              <li>
                <span class="dev">{'name' in who ? who.name : $t('cloud_del_device', { id: who.id })}</span>
                <span class="when">· {m.at ? $t('cloud_del_seen', { date: dateOf(m.at, $locale) }) : $t('cloud_del_seen_unknown')}</span>
              </li>
            {/each}
          </ul>
        </div>
      {/if}
      {#if shown.writtenAfter}<p class="text">{$t('cloud_del_written')}</p>{/if}

      <div class="block">
        <strong>{$t('cloud_del_lose')}</strong>
        <ul>
          {#if shown.mayLose.includes('rows_not_pulled')}<li>{$t('cloud_del_lose_rows')}</li>{/if}
          {#if shown.mayLose.includes('files_not_downloaded')}<li>{$t('cloud_del_lose_files')}</li>{/if}
        </ul>
      </div>
      <Notice tone="danger">{$t('cloud_del_final')}</Notice>
      <label class="ack">
        <input type="checkbox" bind:checked={understood} disabled={busy} />
        <span>{$t('cloud_del_ack')}</span>
      </label>
      {#if error}<Notice tone="danger">{error}</Notice>{/if}
    </div>
  {/if}
  {#snippet footer()}
    <button class="btn btn-ghost" type="button" disabled={busy} onclick={() => (open = false)}>{$t('common_cancel')}</button>
    <button class="btn btn-danger" type="button" disabled={busy || !understood || !shown} onclick={go}>{$t('cloud_del_go')}</button>
  {/snippet}
</Dialog>

<style>
  .body { display: flex; flex-direction: column; gap: var(--sp-3); }
  .text { margin: 0; font-size: var(--fs-base); line-height: var(--lh-base); color: var(--text-2); }
  .block { display: flex; flex-direction: column; gap: var(--sp-1); font-size: var(--fs-sm); color: var(--text); }
  ul { margin: 0; padding-left: var(--sp-5); display: flex; flex-direction: column; gap: var(--sp-1); color: var(--text-2); line-height: var(--lh-snug); }
  .dev { font-family: var(--font-mono, monospace); color: var(--text); }
  .when { margin-left: var(--sp-2); color: var(--text-3); }
  .ack { display: flex; align-items: flex-start; gap: var(--sp-3); font-size: var(--fs-base); line-height: var(--lh-snug); cursor: pointer; color: var(--text-body); }
  .ack input { margin-top: 1px; }
</style>
