<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The safety code of a pair (internal/pq-plan.md 7а): twelve groups of five digits, the same on both devices, and
  its QR. Checked by the camera of a phone (their QR on their screen), or by the person's word «Коды совпадают» after
  comparing the digits in person or by voice. A checked code can have its check taken back.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import QrScanner from '$lib/core/ui/QrScanner.svelte';
  import { svgSrc } from '$lib/core/ui/qrPicture';
  import { toast } from '$lib/core/ui/toast.svelte';
  import { messengerApi, messengerError, type PqPeerView } from '../api';
  import { onPhone } from '../shared/phone';
  import { date } from '../shared/time';
  import { codeState, isSafetyQr } from './safety';

  interface Props {
    open: boolean;
    peer: string;
    name: string;
    view: PqPeerView;
    /** The check changed: the block reads the view again. */
    onchanged: () => void;
  }
  let { open = $bindable(), peer, name, view, onchanged }: Props = $props();

  const phone = onPhone();
  const check = $derived(codeState(view));
  let scanning = $state(false);
  let busy = $state(false);
  let error = $state('');

  async function verify(qr: string | null) {
    busy = true;
    error = '';
    try {
      await messengerApi.pq.verify(peer, qr, qr ? null : (view.code_mark ?? null));
      toast.success($t('msg_pq_code_done'));
      onchanged();
      open = false;
    } catch (e) {
      // A refusal of the command is `{ code, message }` with its word in the message: a sentence of pq/codes.ts.
      error = messengerError(e);
    } finally {
      busy = false;
    }
  }

  async function unverify() {
    busy = true;
    try {
      await messengerApi.pq.unverify(peer);
      onchanged();
      open = false;
    } catch (e) {
      error = messengerError(e);
    } finally {
      busy = false;
    }
  }

  function scanned(text: string) {
    scanning = false;
    if (!isSafetyQr(text)) {
      error = $t('msg_pq_code_not_code');
      return;
    }
    void verify(text);
  }
</script>

<Dialog bind:open title={$t('msg_pq_sec_code')} width="440px" onclose={() => (error = '')}>
  <div class="body">
    <p class="text">{$t('msg_pq_code_text', { name })}</p>
    {#if view.code?.length}
      <div class="code" aria-label={view.code.join(' ')}>
        {#each view.code as group, i (i)}<span>{group}</span>{/each}
      </div>
    {/if}
    {#if view.qr}
      <img class="qr" src={svgSrc(view.qr)} alt={$t('msg_pq_sec_code')} />
    {/if}
    <p class="why">{$t('msg_pq_code_why')}</p>
    {#if check === 'verified' && view.verified_at}
      <Notice tone="ok">{$t('msg_pq_sec_verified', { date: date(view.verified_at) })}</Notice>
    {:else if check === 'lost'}
      <Notice tone="warn">{$t('msg_pq_sec_lost')}</Notice>
    {/if}
    {#if error}<Notice tone="danger">{error}</Notice>{/if}
  </div>
  {#snippet footer()}
    {#if check === 'verified'}
      <button class="btn btn-ghost" type="button" disabled={busy} onclick={unverify}>{$t('msg_pq_code_unverify')}</button>
    {:else}
      <!-- A check the code of now no longer matches can be taken back too, without meeting again: its warning goes. -->
      {#if check === 'lost'}
        <button class="btn btn-ghost" type="button" disabled={busy} onclick={unverify}>{$t('msg_pq_code_unverify')}</button>
      {/if}
      <!-- On a phone the camera is the stronger check and the first button; the word of the person stays beside it. -->
      <button class="btn" class:btn-primary={!phone} class:btn-ghost={phone} type="button" disabled={busy} onclick={() => void verify(null)}><Icon name="check" size={18} />{$t('msg_pq_code_match')}</button>
      {#if phone}
        <button class="btn btn-primary" type="button" disabled={busy} onclick={() => (scanning = true)}><Icon name="scan" size={18} />{$t('msg_pq_code_scan')}</button>
      {/if}
    {/if}
  {/snippet}
</Dialog>

{#if scanning}
  <QrScanner
    title={$t('msg_pq_code_scan_title')}
    hint={$t('msg_pq_code_scan_hint')}
    manual={$t('msg_pq_code_scan_manual')}
    words={{
      starting: $t('msg_inv_scan_starting'),
      denied: $t('msg_inv_scan_denied'),
      failed: $t('msg_inv_scan_failed'),
      retry: $t('msg_inv_scan_retry'),
      openSettings: $t('msg_inv_scan_open_settings'),
    }}
    onresult={scanned}
    onclose={() => (scanning = false)}
  />
{/if}

<style>
  .body { display: flex; flex-direction: column; gap: var(--sp-3); }
  .text, .why { margin: 0; font-size: var(--fs-sm); line-height: var(--lh-snug); color: var(--text-2); }
  .code {
    display: grid; grid-template-columns: repeat(4, 1fr); gap: var(--sp-2) var(--sp-3); padding: var(--sp-3) var(--sp-4);
    background: var(--surface-3); border: 1px solid var(--border); border-radius: var(--radius-lg);
    font-family: var(--font-mono); font-size: var(--fs-md); font-weight: var(--fw-bold); letter-spacing: 0.04em; text-align: center; color: var(--text);
  }
  .qr { align-self: center; width: 168px; height: 168px; padding: var(--sp-2); background: #fff; border-radius: var(--radius); }
</style>
