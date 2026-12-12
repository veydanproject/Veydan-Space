<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The card of the account: its key, «Export backup» and the removal of the key. An exported backup counts as a copy of
  the protection key only once the person ticks «I have saved it» (№2 of the review of 2026-12-12, `BackupLine`): making
  it notes nothing, and a panel closed before the tick leaves no copy behind.
-->
<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { locale, localeTag, t, type TranslationKey } from '$lib/core/i18n';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { stamp } from '../shared/time';
  import Icon from '$lib/core/Icon.svelte';
  import { messengerStore } from '../store.svelte';
  import { messengerError, type MessengerIdentity } from '../api';
  import CopyField from './CopyField.svelte';
  import { pqStore } from '../pq/pqStore.svelte';
  import { BackupLine } from '../pq/backupLine.svelte';
  import { pqFlowRefusal } from '../pq/codes';
  import { goneCopy } from '../pq/logic';
  import { followSyncProgress, isUnsynced, listOf, localNotice, readUnsynced, unsyncedCause, type LocalPart } from './unsynced';

  interface Props { identity: MessengerIdentity }
  let { identity }: Props = $props();

  type Panel = 'none' | 'export' | 'delete';
  let panel = $state<Panel>('none');
  let busy = $state(false);
  let error = $state('');
  let exportPassword = $state('');
  /** The backup made by «Export backup», until the panel closes; a copy only once it is ticked. */
  const exported = new BackupLine();
  let ticked = $state(false);
  const tr = (key: string) => $t(key as 'msg_title');
  /**
   * The last sync of the account before its key goes did not end, and why in words: the person syncs again (the
   * key goes when it ends), or removes the key all the same (platform-spec 9.9).
   */
  let unsynced = $state<TranslationKey | null>(null);
  /** The last sync runs before the key goes: its progress is shown on the button. */
  let syncing = $state(false);
  let progress = $state<number | null>(null);
  /**
   * What this device holds of the account that no vault holds, where another key would erase it and no last sync
   * carries it first (sync off, or never on): said before the key goes (QA 2026-12-10 round 3, F-2).
   */
  let local = $state<LocalPart[] | null>(null);
  const localList = $derived(local ? listOf(local.map((p) => $t(p.key, { n: String(p.n) })), localeTag($locale)) : '');
  const percent = $derived(syncing && progress !== null ? Math.round(progress) : null);

  // The progress of the last sync comes from the events of sync, heard while the card is on the screen.
  onMount(() => {
    let off: (() => void) | null = null;
    let gone = false;
    void followSyncProgress((p) => (progress = p)).then((fn) => (gone ? fn() : (off = fn)));
    return () => {
      gone = true;
      off?.();
    };
  });

  const locked = $derived(!messengerStore.secretsUnlocked);
  /** The protection key leaves with the key (D19): whether a copy of it is kept, as the status says now (row 24). */
  const gone = $derived(goneCopy(pqStore.status));

  // Closed with a backup shown and not ticked: it is no copy.
  onDestroy(() => exported.leave());

  function open(p: Panel) {
    exported.reset();
    panel = p; error = ''; ticked = false; exportPassword = ''; unsynced = null; local = null;
    // A backup made a moment ago counts: the copies are read again before the warning is read.
    if (p === 'delete') pqStore.reload().catch(() => {});
    // What no vault holds is counted when the panel opens: a note made a moment ago counts too.
    if (p === 'delete') void readUnsynced().then((c) => { if (panel === 'delete') local = localNotice(c); });
  }

  async function doExport() {
    error = '';
    if ([...exportPassword.normalize('NFKC')].length < 8) { error = $t('msg_id_err_password_short'); return; }
    busy = true;
    try {
      if (await exported.make(exportPassword)) { exportPassword = ''; ticked = false; }
      else error = messengerError(exported.failure);
    } finally { busy = false; }
  }

  /** The tick: now the backup counts as a copy. A word the messenger did not take unticks the box and says why. */
  async function keepExported() {
    if (!ticked) return;
    error = '';
    if (await exported.keep()) return;
    ticked = false;
    error = pqFlowRefusal(exported.failure, tr);
  }

  /**
   * Without `force` the last sync of the account runs first and the key goes when it ends — the first press,
   * and «Sync and remove» after a sync that did not end; `force`: the person chose to remove the key though it
   * did not end.
   */
  async function doDelete(force = false) {
    error = '';
    busy = true;
    syncing = !force;
    progress = null;
    try { await messengerStore.deleteIdentity(force); panel = 'none'; unsynced = null; }
    catch (e) {
      if (!force && isUnsynced(e)) unsynced = unsyncedCause(e);
      else error = messengerError(e);
    }
    finally { busy = false; syncing = false; }
  }
  /** The button while the last sync runs: its words, and how far it is in the way of the language. */
  const syncingLabel = $derived(
    percent !== null && percent > 0
      ? `${$t('msg_id_delete_syncing')} ${new Intl.NumberFormat($locale, { style: 'percent' }).format(percent / 100)}`
      : $t('msg_id_delete_syncing'),
  );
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
      {#if exported.made}
        <CopyField label={$t('msg_pq_step_line')} value={exported.made.line} mono />
        <p class="muted">{$t('msg_id_export_hint_done')}</p>
        <!-- DS-STUB: the design system has no pattern for a confirming tick under a secret to keep; as the key backup of
             the mandatory screen (PqLine) has it. -->
        <label class="confirm">
          <input type="checkbox" bind:checked={ticked} disabled={exported.busy || exported.kept} onchange={keepExported} />
          <span>{$t('msg_pq_line_kept')}</span>
        </label>
        {#if error}<div class="error-msg" role="alert">{error}</div>{/if}
      {:else}
        <p class="muted">{$t('msg_id_export_text')}</p>
        <!-- A backup exported before and closed without the tick: it is no copy, and it is not shown again. -->
        {#if pqStore.lineUnkept}<p class="muted">{$t('msg_pq_line_unkept')}</p>{/if}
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
        <p>{$t('msg_id_delete_switch')}</p>
      </div>
      {#if local}
        <Notice tone="warn">{$t('msg_id_delete_local', { what: localList })}</Notice>
      {/if}
      {#if unsynced}
        <Notice tone="warn">{$t('msg_id_delete_unsynced')} {$t(unsynced)} {$t('msg_id_delete_unsynced_lost')}</Notice>
      {/if}
      {#if error}<Notice tone="danger">{error}</Notice>{/if}
      <div class="actions end">
        <button class="btn btn-ghost" disabled={busy} onclick={() => open('none')}>{$t('common_back')}</button>
        {#if unsynced}
          <button class="btn btn-primary" disabled={busy} onclick={() => doDelete()}>{syncing ? syncingLabel : $t('msg_id_delete_retry')}</button>
          <button class="btn btn-danger" disabled={busy} onclick={() => doDelete(true)}>{$t('msg_id_delete_anyway')}</button>
        {:else}
          <button class="btn btn-danger" disabled={busy} onclick={() => doDelete()}>{syncing ? syncingLabel : $t('common_remove')}</button>
        {/if}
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
  .confirm { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); color: var(--text-body); cursor: pointer; }
  .confirm input { margin-top: 3px; }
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
