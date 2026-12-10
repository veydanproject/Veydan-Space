<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The copy of a new key, made again (F1 of the second QA of 2026-12-10): the app closed on the backup of a new
  account before the person said it was kept, and that backup was never stored, so it cannot be shown again. A new
  password, asked twice as at the creation, makes a new backup (`messengerStore.remakeBackup`), which the step that
  holds this shows with BackupReveal and its «I have saved it», as at the first start.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { messengerError } from '../api';
  import { messengerStore } from '../store.svelte';

  let password = $state('');
  let password2 = $state('');
  let busy = $state(false);
  let error = $state('');
  const locked = $derived(!messengerStore.secretsUnlocked);

  async function make() {
    error = '';
    if ([...password.normalize('NFKC')].length < 8) { error = $t('msg_id_err_password_short'); return; }
    if (password.normalize('NFKC') !== password2.normalize('NFKC')) { error = $t('msg_id_err_password_mismatch'); return; }
    busy = true;
    try {
      await messengerStore.remakeBackup(password);
      password = ''; password2 = '';
    } catch (e) { error = messengerError(e); }
    finally { busy = false; }
  }
</script>

<form class="again" onsubmit={(e) => { e.preventDefault(); void make(); }}>
  <div class="card-title"><Icon name="key" size={16} /> {$t('msg_ob_password_title')}</div>
  <p class="text">{$t('msg_id_backup_again')}</p>
  <label class="field">
    <span>{$t('msg_id_backup_password')}</span>
    <input type="password" bind:value={password} autocomplete="new-password" disabled={busy} />
  </label>
  <label class="field">
    <span>{$t('msg_id_backup_password_repeat')}</span>
    <input type="password" bind:value={password2} autocomplete="new-password" disabled={busy} />
  </label>
  {#if error}<p class="error-msg" role="alert">{error}</p>{/if}
  <div class="actions">
    <button type="submit" class="btn btn-primary" disabled={busy || locked || !password || !password2}>{$t('msg_pq_line_make')}</button>
  </div>
</form>

<style>
  .again { display: flex; flex-direction: column; gap: var(--sp-3); }
  .card-title { display: flex; align-items: center; gap: var(--sp-2); }
  .text { margin: 0; font-size: var(--fs-sm); color: var(--text-2); line-height: var(--lh-snug); }
  .field { display: flex; flex-direction: column; gap: 6px; }
  .field span { color: var(--text-2); font-size: var(--fs-sm); font-weight: var(--fw-bold); }
  .field input {
    font: inherit; color: var(--text); background: var(--surface-3); border: 1px solid var(--border);
    border-radius: var(--radius); min-height: 44px; padding: 0 var(--sp-3);
  }
  .error-msg { margin: 0; font-size: var(--fs-sm); color: var(--danger-text); }
  .actions { display: flex; justify-content: flex-end; }
</style>
