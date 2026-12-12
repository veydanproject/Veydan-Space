<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The key backup, made (again): a password asked twice (as the onboarding does), then the line to copy and
  keep. With the secret of the account this device holds it carries it too (`messenger_identity_export`).
  The copy counts only when the person says it is kept (№1 and №2 of the review of 2026-12-12): making it notes
  nothing, the tick tells the messenger by the names of the line made (`backupLine.svelte.ts`,
  `messenger_pq_backup_kept`), and the status counts it from then on — so «Done» of the mandatory screen cannot open
  before the tick, and a screen left before it comes back with no copy and the form, saying the line shown before is
  lost (`pqStore.lineUnkept`). `onwait` tells the screen that a line is shown and not kept yet. Used by the mandatory
  screen (D30, without Cloud) and by the settings («make the key backup again», row 24).
-->
<script lang="ts">
  import { onDestroy } from 'svelte';
  import { t } from '$lib/core/i18n';
  import CopyField from '../identity/CopyField.svelte';
  import { BackupLine } from './backupLine.svelte';
  import { pqFlowRefusal } from './codes';
  import { mayExport } from './logic';
  import { pqStore } from './pqStore.svelte';

  interface Props {
    /** The line was made and the person says it is kept (the messenger took the word and the status was read again). */
    onkept?: () => void;
    /** A line is shown and not yet kept (`true`), or no longer (`false`). */
    onwait?: (waiting: boolean) => void;
  }
  let { onkept, onwait }: Props = $props();

  const tr = (key: string) => $t(key as 'msg_title');

  const flow = new BackupLine();
  let password = $state('');
  let password2 = $state('');
  let ticked = $state(false);
  let error = $state('');

  $effect(() => {
    onwait?.(flow.waiting);
    return () => onwait?.(false);
  });
  // Left before the tick: that line is no copy and is not shown again.
  onDestroy(() => flow.leave());

  /** Never a backup of a secret this device does not hold: it would carry no key. */
  const canMake = $derived(mayExport(pqStore.status));

  async function make() {
    error = '';
    if (!canMake) return;
    if ([...password.normalize('NFKC')].length < 8) { error = $t('msg_id_err_password_short'); return; }
    if (password.normalize('NFKC') !== password2.normalize('NFKC')) { error = $t('msg_id_err_password_mismatch'); return; }
    if (await flow.make(password)) {
      password = ''; password2 = ''; ticked = false;
    } else {
      error = pqFlowRefusal(flow.failure, tr);
    }
  }

  /** The person says it is kept: now the copy counts. A word the messenger did not take unticks the box and says why. */
  async function keep() {
    if (!ticked) return;
    error = '';
    if (await flow.keep()) {
      onkept?.();
      return;
    }
    ticked = false;
    error = pqFlowRefusal(flow.failure, tr);
  }
</script>

<div class="line">
  {#if flow.made}
    <CopyField label={$t('msg_pq_line_label')} value={flow.made.line} mono />
    <p class="hint">{$t('msg_pq_line_hint')}</p>
    <label class="confirm">
      <input type="checkbox" bind:checked={ticked} disabled={flow.busy || flow.kept} onchange={keep} />
      <span>{$t('msg_pq_line_kept')}</span>
    </label>
    {#if error}<div class="error-msg" role="alert">{error}</div>{/if}
  {:else}
    <!-- A line made on a screen left before the tick: it is no copy, and it is not shown again. -->
    {#if pqStore.lineUnkept}<p class="hint">{$t('msg_pq_line_unkept')}</p>{/if}
    <label class="field">
      <span>{$t('msg_id_backup_password')}</span>
      <input type="password" bind:value={password} autocomplete="new-password" disabled={flow.busy} />
    </label>
    <label class="field">
      <span>{$t('msg_id_backup_password_repeat')}</span>
      <input type="password" bind:value={password2} autocomplete="new-password" disabled={flow.busy} onkeydown={(e) => e.key === 'Enter' && make()} />
    </label>
    {#if error}<div class="error-msg" role="alert">{error}</div>{/if}
    <div class="actions">
      <button class="btn btn-primary" disabled={flow.busy || !canMake || !password || !password2} onclick={make}>{$t('msg_pq_line_make')}</button>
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
