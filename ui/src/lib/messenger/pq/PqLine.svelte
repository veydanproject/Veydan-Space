<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The key backup, made (again): a password asked twice (as the onboarding does), then the line to copy and
  keep. With the secret of the account this device holds it carries it too (`messenger_identity_export`).
  The copy counts only when the person says it is kept: the status is read again then, never when the line
  is made, so «Done» of the mandatory screen cannot open before the tick (`onwait` tells the screen that a
  line is shown and not kept yet). Used by the mandatory screen (D30, without Cloud) and by the settings
  («make the key backup again», row 24).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import { messengerApi } from '../api';
  import CopyField from '../identity/CopyField.svelte';
  import { pqFlowRefusal } from './codes';
  import { mayExport } from './logic';
  import { pqStore } from './pqStore.svelte';

  interface Props {
    /** The line was made and the person says it is kept (the status is read again before this). */
    onkept?: () => void;
    /** A line is shown and not yet kept (`true`), or no longer (`false`). */
    onwait?: (waiting: boolean) => void;
  }
  let { onkept, onwait }: Props = $props();

  const tr = (key: string) => $t(key as 'msg_title');

  let password = $state('');
  let password2 = $state('');
  let line = $state('');
  let kept = $state(false);
  let busy = $state(false);
  let error = $state('');

  $effect(() => {
    onwait?.(!!line && !kept);
    return () => onwait?.(false);
  });

  /** Never a backup of a secret this device does not hold: it would carry no key. */
  const canMake = $derived(mayExport(pqStore.status));

  async function make() {
    error = '';
    if (!canMake) return;
    if ([...password.normalize('NFKC')].length < 8) { error = $t('msg_id_err_password_short'); return; }
    if (password.normalize('NFKC') !== password2.normalize('NFKC')) { error = $t('msg_id_err_password_mismatch'); return; }
    busy = true;
    try {
      line = await messengerApi.identity.export(password);
      password = ''; password2 = '';
    } catch (e) {
      error = pqFlowRefusal(e, tr);
    } finally {
      busy = false;
    }
  }

  /** The person says it is kept: now the copy counts. */
  async function keep() {
    if (!kept) return;
    await pqStore.reload().catch(() => {});
    onkept?.();
  }
</script>

<div class="line">
  {#if line}
    <CopyField label={$t('msg_pq_line_label')} value={line} mono />
    <p class="hint">{$t('msg_pq_line_hint')}</p>
    <label class="confirm">
      <input type="checkbox" bind:checked={kept} onchange={keep} />
      <span>{$t('msg_pq_line_kept')}</span>
    </label>
  {:else}
    <label class="field">
      <span>{$t('msg_id_backup_password')}</span>
      <input type="password" bind:value={password} autocomplete="new-password" disabled={busy} />
    </label>
    <label class="field">
      <span>{$t('msg_id_backup_password_repeat')}</span>
      <input type="password" bind:value={password2} autocomplete="new-password" disabled={busy} onkeydown={(e) => e.key === 'Enter' && make()} />
    </label>
    {#if error}<div class="error-msg" role="alert">{error}</div>{/if}
    <div class="actions">
      <button class="btn btn-primary" disabled={busy || !canMake || !password || !password2} onclick={make}>{$t('msg_pq_line_make')}</button>
    </div>
  {/if}
</div>

<style>
  .line { display: flex; flex-direction: column; gap: var(--sp-3); }
  .hint { margin: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .confirm { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); color: var(--text-body); cursor: pointer; }
  .confirm input { margin-top: 3px; }
  .actions { display: flex; justify-content: flex-end; }
  .field { display: flex; flex-direction: column; gap: 6px; }
  .field span { color: var(--text-2); font-size: var(--fs-sm); font-weight: var(--fw-bold); }
  .field input {
    font: inherit; color: var(--text); background: var(--surface-3); border: 1px solid var(--border);
    border-radius: var(--radius); min-height: 44px; padding: 0 var(--sp-3);
  }
  .error-msg { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); color: var(--danger-text); }
  .line :global(.copy-field code) { background: var(--surface-3); border: 1px solid var(--border); word-break: break-all; }
</style>
