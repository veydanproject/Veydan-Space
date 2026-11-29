<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The head of a message's menu: six reactions in reach, the emoji I use
  most first, and "more" for the whole picker in their place. Emoji that are
  already mine on the message are marked; picking one again takes it back.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import EmojiPicker from '../shared/emoji/EmojiPicker.svelte';
  import { usageStore } from '../shared/emoji/usageStore.svelte';
  import type { MessengerMessage } from '../api';
  import { freeze, shown, takeSnapshot } from '../shared/emoji/snapshot';
  import { quickSet } from './quick-reactions';

  interface Props {
    message: MessengerMessage;
    /** The whole picker instead of the strip. */
    more: boolean;
    onmore: () => void;
    onreact: (emoji: string) => void;
  }
  let { message: m, more, onmore, onreact }: Props = $props();

  // Read when the menu opens: a reaction moves its emoji first in the store, not under the finger.
  let snap = $state<string[] | null>(takeSnapshot(usageStore.popular));
  const quick = $derived(quickSet(shown(snap, usageStore.popular)));

  function react(e: string) {
    snap = freeze(snap, usageStore.popular);
    onreact(e);
  }
  const mine = $derived(new Set(m.reactions.filter((r) => r.mine).map((r) => r.emoji)));
</script>

{#if more}
  <div class="more-picker"><EmojiPicker variant="inline" onpick={onreact} /></div>
{:else}
  <div class="strip msg-font" role="group" aria-label={$t('msg_react_title')}>
    {#each quick as e (e)}
      <button class="quick" class:mine={mine.has(e)} aria-pressed={mine.has(e)} onclick={() => react(e)}>{e}</button>
    {/each}
    <button class="quick other" onclick={onmore} title={$t('msg_react_more')} aria-label={$t('msg_react_more')}>
      <Icon name="smile-plus" size={16} />
    </button>
  </div>
{/if}

<style>
  /* Every reaction fits whatever the menu's width: the circles share the row and shrink, at most 40 (44 on touch). */
  .strip { display: flex; align-items: center; justify-content: space-between; gap: 2px; padding: 0 var(--sp-1); white-space: normal; box-sizing: border-box; min-width: 0; }
  .quick {
    flex: 1 1 0; min-width: 0; max-width: 40px; aspect-ratio: 1; display: inline-flex; align-items: center; justify-content: center;
    padding: 0; border: 1px solid transparent; border-radius: 50%;
    background: none; font: inherit; font-size: var(--fs-xl); line-height: var(--lh-icon); cursor: pointer; color: var(--text-2);
  }
  .quick:hover { background: var(--surface-hover, var(--surface-3)); }
  .quick.mine { border-color: var(--accent); background: var(--accent-tint); }
  .quick.other { font-size: inherit; background: var(--surface-3); }
  .quick:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: -2px; }
  .more-picker { width: 300px; max-width: 100%; white-space: normal; }
  @media (pointer: coarse) {
    .quick { max-width: 44px; font-size: 26px; }
    .more-picker { width: 100%; }
  }
</style>
