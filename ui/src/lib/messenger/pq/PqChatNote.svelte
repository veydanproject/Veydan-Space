<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  One calm line in an open chat while this device is not confirmed (internal/pq-plan.md D31): some new protected
  messages wait for it. By one chat it cannot be told (the sealed wrap hides the sender), so the line is general
  and stands only with the state «needs confirmation» (`unconfirmedStrip`), as the strip over the list.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { pqStore } from './pqStore.svelte';
  import { unconfirmedStrip } from './logic';

  const note = $derived(unconfirmedStrip(pqStore.status));
</script>

{#if note && pqStore.screen !== 'confirm'}
  <!-- DS-STUB: a quiet line under the header of a chat (the design system has the strips of the list only); it borrows their shape. -->
  <div class="note" role="status">
    <Icon name="shield-question" size={16} />
    <span class="text">{$t('msg_pq_chat_note')}</span>
    <button class="btn btn-ghost btn-sm act" onclick={() => pqStore.reconfirm()}>{$t('msg_pq_confirm_btn')}</button>
  </div>
{/if}

<style>
  .note {
    display: flex; flex-wrap: wrap; align-items: center; gap: var(--sp-2) var(--sp-3); margin: var(--sp-2) var(--sp-3);
    padding: var(--sp-2) var(--sp-3); border-radius: var(--radius-lg); background: var(--bubble-in-bg); border: 1px solid var(--bubble-in-border);
    font-size: var(--fs-sm); color: var(--text-2);
  }
  .note > :global(svg) { flex-shrink: 0; color: var(--accent-text); }
  /* A phone: the button does not squeeze the line into a column, it stands under it. */
  .text { flex: 1 1 16rem; min-width: 0; line-height: var(--lh-snug); }
  .act { margin-left: auto; flex-shrink: 0; }
</style>
