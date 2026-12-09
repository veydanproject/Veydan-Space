<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { stamp } from '../shared/time';
  import Icon from '$lib/core/Icon.svelte';
  import { messengerStore } from '../store.svelte';
  import { messengerError, type MessengerIdentity } from '../api';
  import CopyField from './CopyField.svelte';
  import { pqStore } from '../pq/pqStore.svelte';
  import { goneCopy } from '../pq/logic';

  interface Props { identity: MessengerIdentity }
  let { identity }: Props = $props();

  type Panel = 'none' | 'export' | 'delete';
  let panel = $state<Panel>('none');
  let busy = $state(false);
  let error = $state('');
  let exportPassword = $state('');
  let exported = $state('');

  const locked = $derived(!messengerStore.secretsUnlocked);
  /** The protection key leaves with the key (D19): whether a copy of it is kept, as the status says now (row 24). */
  const gone = $derived(goneCopy(pqStore.status));

  function open(p: Panel) {
    panel = p; error = ''; exported = ''; exportPassword = '';
    // A backup made a moment ago counts: the copies are read again before the warning is read.
    if (p === 'delete') pqStore.reload().catch(() => {});
  }

  async function doExport() {
    error = '';
    if ([...exportPassword.normalize('NFKC')].length < 8) { error = $t('msg_id_err_password_short'); return; }
    busy = true;
    try { exported = await messengerStore.exportIdentity(exportPassword); exportPassword = ''; }
    catch (e) { error = messengerError(e); }
    finally { busy = false; }
  }

  async function doDelete() {
    error = '';
    busy = true;
    try { await messengerStore.deleteIdentity(); panel = 'none'; }
    catch (e) { error = messengerError(e); }
    finally { busy = false; }
  }
</script>

<div class="card identity">
  <div class="card-title">{$t('msg_id_title')}</div>
  <CopyField label={$t('msg_id_npub')} value={identity.npub} />
  <div class="meta">{$t('msg_id_created', { date: stamp(identity.created_at) })}</div>

  {#if locked}
    <div class="locked-note"><Icon name="lock-square-rounded" size={14} /><span>{$t('msg_id_locked')}</span></div>
  {/if}

  <div class="actions">
    <button class="btn btn-ghost" disabled={locked} onclick={() => open(panel === 'export' ? 'none' : 'export')}>
      <Icon name="file-export" size={18} />{$t('msg_id_export_btn')}
    </button>
    <button class="btn btn-danger-soft" disabled={locked} onclick={() => open(panel === 'delete' ? 'none' : 'delete')}>
      <Icon name="trash-2" size={18} />{$t('msg_id_delete_btn')}
    </button>
  </div>

  {#if panel === 'export'}
    <div class="panel">
      {#if exported}
        <CopyField label={$t('msg_id_ncryptsec')} value={exported} mono />
        <p class="muted">{$t('msg_id_export_hint_done')}</p>
      {:else}
        <p class="muted">{$t('msg_id_export_text')}</p>
        <label class="field">
          <span>{$t('msg_id_backup_password')}</span>
          <input type="password" bind:value={exportPassword} autocomplete="new-password" disabled={busy} />
        </label>
        {#if error}<div class="error-msg">{error}</div>{/if}
        <div class="actions end">
          <button class="btn btn-primary" disabled={busy} onclick={doExport}>{$t('msg_id_export_confirm')}</button>
        </div>
      {/if}
    </div>
  {:else if panel === 'delete'}
    <div class="panel">
      <div class="warn">
        <p>{$t('msg_id_delete_warning')}</p>
        {#if gone === 'kept'}
          <p>{$t('msg_pq_gone_kept')}</p>
        {:else if gone === 'none'}
          <p>{$t('msg_pq_gone_none')} {$t('msg_id_delete_pq_export')}</p>
        {/if}
      </div>
      {#if error}<Notice tone="danger">{error}</Notice>{/if}
      <div class="actions end">
        <button class="btn btn-ghost" disabled={busy} onclick={() => open('none')}>{$t('common_back')}</button>
        <button class="btn btn-danger" disabled={busy} onclick={doDelete}>{$t('common_remove')}</button>
      </div>
    </div>
  {/if}
</div>

<style>
  .card.identity { display: flex; flex-direction: column; gap: var(--sp-3); }
  /* The key in a field on the card; its label as every caption of the page. */
  .identity :global(.copy-field .label) { font-size: var(--fs-sm); font-weight: var(--fw-bold); }
  .identity :global(.copy-field .row) { align-items: center; }
  .identity :global(.copy-field code) { background: var(--surface-3); border: 1px solid var(--border); }
  .meta { color: var(--text-3); font-size: var(--fs-xs); }
  .muted { color: var(--text-2); font-size: var(--fs-sm); margin: 0; }
  .locked-note {
    display: flex; align-items: center; gap: var(--sp-2);
    font-size: var(--fs-sm); color: var(--text-2);
    background: var(--surface-3); border-radius: var(--radius-sm); padding: var(--sp-2) var(--sp-3);
  }
  .actions { display: flex; gap: var(--sp-2); flex-wrap: wrap; }
  .actions .btn :global(svg) { flex-shrink: 0; }
  .actions.end { justify-content: flex-end; }
  .panel {
    display: flex; flex-direction: column; gap: var(--sp-3);
    border-top: 1px solid var(--border); padding-top: var(--sp-3);
  }
  .warn {
    display: flex; flex-direction: column; gap: var(--sp-2);
    margin: 0; font-size: var(--fs-sm); color: var(--text-body);
    background: var(--danger-bg); border-radius: var(--radius-md); padding: var(--sp-2) var(--sp-3);
  }
  .warn p { margin: 0; }
  .field { display: flex; flex-direction: column; gap: 6px; font-size: var(--fs-sm); }
  .field span { color: var(--text-2); font-size: var(--fs-sm); font-weight: var(--fw-bold); }
  .field input {
    font: inherit; color: var(--text);
    background: var(--surface-3); border: 1px solid var(--border); border-radius: var(--radius);
    min-height: 44px; padding: 0 var(--sp-3);
  }
  .field input:focus { outline: none; border-color: var(--accent-border); }
</style>
