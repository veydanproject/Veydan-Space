<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The way to «QR»: a screen of its own on the phone (where it also scans by the camera), a dialog on the desktop (where it reads a picture). -->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { goto } from '$app/navigation';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import { openChat } from '../content/actions';
  import { onPhone } from '../shared/phone';
  import { qrHref } from '../mobile/routes';
  import MyQr from './MyQr.svelte';

  interface Props {
    /** Only the icon (a header's action), else the icon and the words. */
    icon?: boolean;
    disabled?: boolean;
  }
  let { icon = false, disabled = false }: Props = $props();

  const phone = onPhone();
  let open = $state(false);
  /** MyQr's actions, kept in the window's footer. */
  let foot = $state<Snippet>();

  function go() {
    if (phone) void goto(qrHref());
    else open = true;
  }
</script>

{#if icon}
  <button class="ibtn" {disabled} onclick={go} aria-label={$t('msg_inv_my_qr')} title={$t('msg_inv_my_qr')}><Icon name="qr-code" size={phone ? 21 : 16} /></button>
{:else}
  <button class="btn btn-ghost btn-sm" {disabled} onclick={go}><Icon name="qr-code" size={13} />{$t('msg_inv_my_qr')}</button>
{/if}

{#if !phone}
  <Dialog bind:open title={$t('msg_inv_my_qr')} width="min(420px, calc(100vw - 24px))" footer={open ? foot : undefined}>
    {#if open}<MyQr bind:foot onchat={(id) => { open = false; openChat(id).catch(() => {}); }} />{/if}
  </Dialog>
{/if}

<style>
  .btn :global(svg) { margin-right: 2px; }
</style>
