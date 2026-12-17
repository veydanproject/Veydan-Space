<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Бот»: the label of an account that says it is a bot (kind 0 `bot: true`),
  beside its name in the list, in the header of the chat and on its page.
  Any account may say so of itself, so the quiet chip vouches for nothing.
  `official`: the bot of Veydan Cloud, whose key is built into the app
  (`bot` of the chat, never the name or the picture of a profile): the chip
  in the accent with a check, «Официальный бот Veydan» in its title, and in
  words with `full` (the page of the bot).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';

  interface Props {
    official?: boolean;
    /** The whole words on the chip: the page of the bot, where there is room. */
    full?: boolean;
  }
  let { official = false, full = false }: Props = $props();

  const hint = $derived($t(official ? 'msg_bot_official' : 'msg_bot_hint'));
</script>

<span class="bot-label" class:official role="img" aria-label={official ? hint : $t('msg_bot_label')} title={hint}>
  {#if official}<Icon name="rosette-discount-check" size={12} />{/if}<span>{official && full ? hint : $t('msg_bot_label')}</span>
</span>

<style>
  /* The tag of the pills, as «Частный» (ServerLabel): 20 high, surface-2, fs-xs. */
  .bot-label {
    display: inline-flex; align-items: center; gap: var(--sp-1); flex-shrink: 0; width: fit-content;
    height: 20px; padding: 0 var(--sp-2); border-radius: var(--radius-pill); border: 1px solid var(--border);
    background: var(--surface-2); color: var(--text-2);
    font-size: var(--fs-xs); font-weight: var(--fw-semibold); line-height: var(--lh-snug); white-space: nowrap;
  }
  .bot-label :global(svg) { flex-shrink: 0; }
  .official { background: var(--accent-tint); color: var(--accent-text-2); border-color: var(--accent-tint-border); }
</style>
