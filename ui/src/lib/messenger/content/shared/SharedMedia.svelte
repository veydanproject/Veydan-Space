<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  What a chat has shared, in short: the latest pictures, and a line per
  section with how many there are. A line opens the section. The same
  block in the panel about a group and about a person.
-->
<script lang="ts">
  import { untrack } from 'svelte';
  import { t } from '$lib/core/i18n';
  import NavRow from '$lib/core/ui/NavRow.svelte';
  import MediaBubble from '../../media/MediaBubble.svelte';
  import { chatStore } from '../../chats/chatStore.svelte';
  import type { SharedSection } from '../../api';
  import { SECTION_ORDER, SECTIONS } from './sections';
  import { sharedStore } from './sharedStore.svelte';

  /** Pictures in the strip. */
  const STRIP = 4;

  interface Props {
    chatId: string;
    onopen: (section: SharedSection) => void;
  }
  let { chatId, onopen }: Props = $props();

  $effect(() => { const id = chatId; return untrack(() => sharedStore.watch(id)); });

  const counts = $derived(sharedStore.counts(chatId));
  const strip = $derived((sharedStore.page(chatId, 'visual')?.messages ?? []).slice(0, STRIP));

  // The strip is read once there is something for it.
  $effect(() => {
    const id = chatId;
    if (counts?.visual && !sharedStore.page(id, 'visual')) untrack(() => sharedStore.open(id, 'visual')).catch(() => {});
  });

  // What this device sends does not come back as an event: the open chat is watched too.
  let last = '';
  $effect(() => {
    if (chatStore.activeId !== chatId) return;
    const tail = chatStore.messages[chatStore.messages.length - 1];
    const now = `${chatStore.messages.length}:${tail?.id}:${tail?.status}`;
    const id = chatId;
    if (last && now !== last) untrack(() => sharedStore.changed(id));
    last = now;
  });
</script>

<section class="shared">
  <div class="label">{$t('msg_shared_title')}</div>
  <div class="box card">
    {#if strip.length}
      <div class="strip">
        {#each strip as m (m.id)}
          <div class="cell"><MediaBubble message={m} variant="tile" small /></div>
        {/each}
      </div>
    {/if}
    <ul class="rows">
      {#each SECTION_ORDER as s (s)}
        <li>
          <NavRow variant="compact" icon={SECTIONS[s].icon} title={$t(SECTIONS[s].label)} count={counts ? counts[s] : '…'} onclick={() => onopen(s)} />
        </li>
      {/each}
    </ul>
  </div>
</section>

<style>
  .shared { display: flex; flex-direction: column; gap: var(--sp-2); }
  /* The title of the block in sentence case, as the other headings of the panel. */
  .label { font-size: var(--fs-base); color: var(--text); font-weight: var(--fw-bold); }
  /* Not clipped: the keyboard's ring of a row stands outside it; the outer rows take the corners for their hover. */
  .box { border-radius: var(--radius-lg); }
  .box > .rows:first-child > li:first-child > :global(.navrow) { border-top-left-radius: var(--radius-lg); border-top-right-radius: var(--radius-lg); }
  .rows > li:last-child > :global(.navrow) { border-bottom-left-radius: var(--radius-lg); border-bottom-right-radius: var(--radius-lg); }
  .strip { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 4px; padding: var(--sp-3) var(--sp-3) var(--sp-2); }
  .cell { aspect-ratio: 1; border-radius: var(--radius-sm); overflow: hidden; }
  /* Small places: the picture or its colour, no file names. */
  .cell :global(.placeholder-name), .cell :global(.size), .cell :global(.center:not(.gone)) { display: none; }
  /* A gone file stays recognisable in a small place: its mark is smaller, not hidden. */
  .cell :global(.center.gone) { width: 24px; height: 24px; margin: -12px 0 0 -12px; }
  .cell :global(.center.gone svg) { width: 14px; height: 14px; }
  .rows { list-style: none; margin: 0; padding: 0; }
  /* A hairline between two lines, over the top of the lower one (inside its height). */
  .rows li + li { position: relative; }
  .rows li + li::before { content: ''; position: absolute; top: 0; left: 0; right: 0; height: 1px; background: var(--divider); pointer-events: none; }
</style>
