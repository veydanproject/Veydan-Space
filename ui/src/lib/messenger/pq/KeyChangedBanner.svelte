<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The warning above a chat whose person's protection key changed after the safety code was checked
  (internal/pq-plan.md 7а): in place of the quiet line «ключ защиты сменился», because the check said the key
  was theirs and this one may not be. Stays until the code is checked again or the check is taken back. On a device
  to be confirmed, which shows no code, it stands too and leads to the confirming (№9 of the review of 2026-12-12).
  While it stands, the quiet lines of the changes it tells are not drawn (quietChanges, ChatWindow).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { messengerStore } from '../store.svelte';
  import { pqStore } from './pqStore.svelte';
  import { lostWay } from './safety';
  import SafetyCode from './SafetyCode.svelte';

  interface Props {
    peer: string;
    name: string;
  }
  let { peer, name }: Props = $props();

  // A chat with myself has no pair to compare: nothing is asked or drawn.
  const view = $derived(peer === messengerStore.identity?.pubkey ? null : pqStore.peerView(peer));
  let codeOpen = $state(false);
  const lost = $derived(lostWay(view));
</script>

{#snippet act()}
  {#if lost === 'verify'}
    <button class="btn btn-sm" type="button" onclick={() => (codeOpen = true)}>{$t('msg_pq_sec_verify')}</button>
  {:else}
    <button class="btn btn-sm" type="button" onclick={() => pqStore.reconfirm()}>{$t('msg_pq_confirm_btn')}</button>
  {/if}
{/snippet}

{#if view && lost}
  <div class="strip">
    <Notice tone="warn" icon="shield-off" role="status" action={lost === 'wait' ? undefined : act}>
      {$t(lost === 'confirm' ? 'msg_pq_key_changed_unconfirmed' : 'msg_pq_key_changed_verified', { name })}
    </Notice>
  </div>
  {#if codeOpen && lost === 'verify'}
    <SafetyCode bind:open={codeOpen} {peer} {name} {view} onchanged={() => void pqStore.loadPeerView(peer)} />
  {/if}
{/if}

<style>
  .strip { width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin: var(--sp-2) auto 0; flex-shrink: 0; }
  .strip :global(.notice) { border-radius: var(--radius-bar); }
  /* The sentence asks for 16rem before the button may stand beside it: on a phone the button goes under it, as in the
     note of an unconfirmed device (№19 of the review of 2026-12-12; beside it, the text was a column of eight lines). */
  .strip :global(.notice .text) { flex-basis: 16rem; }
</style>
