<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The strip above the chats for a device that is not confirmed (internal/pq-plan.md D31, row 24): new protected
  messages stay closed here until it is. The count of those that wait stands only together with that state
  (`unconfirmedStrip`), never alone. The shape of the strips under a header (design system, «Полосы под шапкой»),
  as the archive's.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { pqStore } from './pqStore.svelte';
  import { unconfirmedStrip, unpublishedStrip, waitStrip } from './logic';

  const strip = $derived(unconfirmedStrip(pqStore.status));
  /** The person said «Later» to the wait for the servers: the protection comes by itself, and the strip says so. */
  const waiting = $derived(waitStrip(pqStore.status, pqStore.postponedWait));
  /** The key works on this device and the servers that should hear of it do not answer: told quietly, nothing waits on a screen. */
  const silent = $derived(unpublishedStrip(pqStore.status));
</script>

{#if silent}
  <div class="strip" role="status">
    <span class="tile"><Icon name="shield-question" size={16} /></span>
    <div class="body"><span class="text">{$t(silent.key as 'msg_pq_enabling_silent', { names: silent.names ?? '' })}</span></div>
  </div>
{/if}

{#if waiting}
  <div class="strip" role="status">
    <span class="tile"><Icon name="shield-question" size={16} /></span>
    <div class="body"><span class="text">{$t('msg_pq_enabling_strip')}</span></div>
  </div>
{/if}

{#if strip && pqStore.screen !== 'confirm'}
  <div class="strip" role="status">
    <span class="tile"><Icon name="shield-question" size={16} /></span>
    <div class="body">
      <span class="text">{$t('msg_pq_strip')}</span>
      {#if strip.waiting > 0}<span class="count">{$t('msg_pq_strip_waiting', { n: String(strip.waiting) })}</span>{/if}
    </div>
    <button class="btn btn-ghost act" onclick={() => pqStore.reconfirm()}>{$t('msg_pq_confirm_btn')}</button>
  </div>
{/if}

<style>
  .strip {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--sp-2) var(--sp-3); min-height: 44px; margin: var(--sp-2) 0;
    padding: var(--sp-2) var(--sp-3); border-radius: var(--radius-lg);
    background: var(--bubble-in-bg); border: 1px solid var(--bubble-in-border);
    font-size: var(--fs-sm); color: var(--text-2);
  }
  .tile {
    flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center; width: 28px; height: 28px;
    border-radius: var(--radius-sm); background: var(--accent-bg); color: var(--accent-text);
  }
  .body { flex: 1 1 11rem; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  /* A narrow list: the button does not squeeze the text, it stands under it. */
  .act { margin-left: auto; flex-shrink: 0; }
  .text { line-height: var(--lh-snug); }
  .count { font-size: var(--fs-xs); color: var(--text-3); }
</style>
