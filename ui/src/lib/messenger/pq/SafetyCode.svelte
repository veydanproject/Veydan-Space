<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The safety code of a pair (internal/pq-plan.md 7а): twelve groups of five digits, the same on both devices, and
  its QR. Checked by the camera of a phone (their QR on their screen), or by the person's word «Коды совпадают» after
  comparing the digits in person or by voice. A checked code can have its check taken back. The window keeps the code
  it showed, and the word is on it: a code that changes while it is open is said, and shown only on the person's ask
  (safetyWindow.svelte.ts). The QR carries the logo of the product, as every other code of the app (qrPicture).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import QrScanner from '$lib/core/ui/QrScanner.svelte';
  import { qrPicture } from '$lib/core/ui/qrPicture';
  import { toast } from '$lib/core/ui/toast.svelte';
  import { messengerApi, messengerError, type PqPeerView } from '../api';
  import { onPhone } from '../shared/phone';
  import { date } from '../shared/time';
  import { codeState, isSafetyQr } from './safety';
  import { SafetyWindow } from './safetyWindow.svelte';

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
  // The view of now, as the parent reads it on every event: the window compares it with the code it shows.
  const win = new SafetyWindow(() => peer, () => view, () => onchanged());
  let scanning = $state(false);

  async function verify(qr: string | null) {
    if (!(await win.verify(qr))) return;
    toast.success($t('msg_pq_code_done'));
    onchanged();
    open = false;
  }

  async function unverify() {
    win.busy = true;
    try {
      await messengerApi.pq.unverify(peer);
      onchanged();
      open = false;
    } catch (e) {
      win.error = messengerError(e);
    } finally {
      win.busy = false;
    }
  }

  function scanned(text: string) {
    scanning = false;
    if (!isSafetyQr(text)) {
      win.error = $t('msg_pq_code_not_code');
      return;
    }
    void verify(text);
  }

  /** The picture of the QR shown, the logo in its disc (№18 of the review of 2026-12-12). */
  let qrSrc = $state('');
  $effect(() => {
    const svg = win.shown.qr;
    qrSrc = '';
    if (!svg) return;
    let live = true;
    void qrPicture(svg).then((src) => {
      if (live) qrSrc = src;
    });
    return () => {
      live = false;
    };
  });
</script>

<Dialog bind:open title={$t('msg_pq_sec_code')} width="440px" onclose={() => (win.error = '')}>
  <div class="body">
    <p class="text">{$t('msg_pq_code_text', { name })}</p>
    {#if win.moved}
      <!-- The code compared is gone: its digits and QR go with it, and the code of now waits for the person's ask. -->
      <Notice tone="warn" role="status">{$t('msg_pq_code_moved')}</Notice>
    {:else}
      {#if win.shown.groups.length}
        <div class="code" aria-label={win.shown.groups.join(' ')}>
          {#each win.shown.groups as group, i (i)}<span>{group}</span>{/each}
        </div>
      {/if}
      {#if qrSrc}
        <img class="qr" src={qrSrc} alt={$t('msg_pq_sec_code')} />
      {/if}
    {/if}
    <p class="why">{$t('msg_pq_code_why')}</p>
    {#if check === 'verified' && view.verified_at}
      <Notice tone="ok">{$t('msg_pq_sec_verified', { date: date(view.verified_at) })}</Notice>
    {:else if check === 'lost'}
      <Notice tone="warn">{$t('msg_pq_sec_lost')}</Notice>
    {/if}
    {#if win.error}<Notice tone="danger">{win.error}</Notice>{/if}
  </div>
  {#snippet footer()}
    {#if check === 'verified'}
      <button class="btn btn-ghost" type="button" disabled={win.busy} onclick={unverify}>{$t('msg_pq_code_unverify')}</button>
    {:else}
      <!-- A check the code of now no longer matches can be taken back too, without meeting again: its warning goes. -->
      {#if check === 'lost'}
        <button class="btn btn-ghost" type="button" disabled={win.busy} onclick={unverify}>{$t('msg_pq_code_unverify')}</button>
      {/if}
      {#if win.moved}
        {#if win.renewable}
          <button class="btn btn-primary" type="button" onclick={() => win.renew()}>{$t('msg_pq_code_moved_show')}</button>
        {/if}
      {:else}
        <!-- On a phone the camera is the stronger check and the first button; the word of the person stays beside it. -->
        <button class="btn" class:btn-primary={!phone} class:btn-ghost={phone} type="button" disabled={win.busy} onclick={() => void verify(null)}><Icon name="check" size={18} />{$t('msg_pq_code_match')}</button>
        {#if phone}
          <button class="btn btn-primary" type="button" disabled={win.busy} onclick={() => (scanning = true)}><Icon name="scan" size={18} />{$t('msg_pq_code_scan')}</button>
        {/if}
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
