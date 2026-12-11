<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The warning above a chat whose person's protection key changed after the safety code was checked
  (internal/pq-plan.md 7а): in place of the quiet line «ключ защиты сменился», because the check said the key
  was theirs and this one may not be. Stays until the code is checked again or the check is taken back.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { messengerStore } from '../store.svelte';
  import { pqStore } from './pqStore.svelte';
  import SafetyCode from './SafetyCode.svelte';

  interface Props {
    peer: string;
    name: string;
  }
  let { peer, name }: Props = $props();

  // A chat with myself has no pair to compare: nothing is asked or drawn.
  const view = $derived(peer === messengerStore.identity?.pubkey ? null : pqStore.peerView(peer));
  let codeOpen = $state(false);
</script>

{#if view?.verified_lost}
  <div class="strip">
    <Notice tone="warn" icon="shield-off" role="status">
      {$t('msg_pq_key_changed_verified', { name })}
      {#snippet action()}
        <button class="btn btn-sm" type="button" onclick={() => (codeOpen = true)}>{$t('msg_pq_sec_verify')}</button>
      {/snippet}
    </Notice>
  </div>
  {#if codeOpen}
    <SafetyCode bind:open={codeOpen} {peer} {name} {view} onchanged={() => void pqStore.loadPeerView(peer)} />
  {/if}
{/if}

<style>
  .strip { width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin: var(--sp-2) auto 0; flex-shrink: 0; }
  .strip :global(.notice) { border-radius: var(--radius-bar); }
</style>
