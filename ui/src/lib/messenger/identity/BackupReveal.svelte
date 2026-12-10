<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import CopyField from './CopyField.svelte';

  interface Props {
    npub: string;
    ncryptsec: string;
    onDone: () => void;
  }
  let { npub, ncryptsec, onDone }: Props = $props();

  let confirmed = $state(false);
  // The key backup v2 of an account made with its protection key (pq-plan D38) brings back both; either kind is named
  // as the key backup is everywhere else, never by its format (F1 and W-4 of the QA of 2026-12-10).
  const protectedBackup = $derived(ncryptsec.startsWith('vbackup1'));
</script>

<div class="reveal">
  <div class="card-title"><Icon name="key" size={16} /> {$t('msg_id_backup_title')}</div>
  <p class="warn">{$t(protectedBackup ? 'msg_id_backup_warning_pq' : 'msg_id_backup_warning')}</p>
  <CopyField label={$t('msg_id_npub')} value={npub} />
  <CopyField label={$t('msg_pq_step_line')} value={ncryptsec} mono />
  <label class="confirm">
    <input type="checkbox" bind:checked={confirmed} />
    <span>{$t('msg_id_backup_confirm')}</span>
  </label>
  <div class="actions">
    <button class="btn btn-primary" disabled={!confirmed} onclick={onDone}>{$t('msg_id_backup_done')}</button>
  </div>
</div>

<style>
  .reveal { display: flex; flex-direction: column; gap: var(--sp-3); }
  .card-title { display: flex; align-items: center; gap: var(--sp-2); }
  .warn {
    margin: 0; font-size: var(--fs-sm); color: var(--text-body);
    background: color-mix(in srgb, var(--color-warning) 12%, transparent);
    border: 1px solid color-mix(in srgb, var(--color-warning) 40%, transparent);
    border-radius: var(--radius-md); padding: var(--sp-2) var(--sp-3);
  }
  .confirm { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); color: var(--text-body); cursor: pointer; }
  .confirm input { margin-top: 3px; }
  .actions { display: flex; justify-content: flex-end; }
</style>
