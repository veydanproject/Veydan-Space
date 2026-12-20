<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  What a picked photo of a channel's tray becomes at the level of its
  sending, as a chat's strip says it (ChatWindow's `.pick-size`): made
  smaller as soon as it is picked, its size over the exact size of what is
  sent («16 МБ» over «227 КБ»), or its size alone when it goes as it is. The
  same badge as a video's (PickedVideoSize); nothing while the smaller file
  is made (the tray tells no size of its other files) or at Full.
-->
<script lang="ts">
  import { locale, localeTag } from '$lib/core/i18n';
  import { bytes } from '$lib/messenger/seams/shared';
  import type { Picked, PickedFile } from './picked.svelte';

  let { picked, file }: { picked: Picked; file: PickedFile } = $props();

  const label = $derived(picked.photoWords(file, (n) => bytes(n, localeTag($locale))));
</script>

{#if label}
  <span class="vsize">
    <span>{label.size}</span>{#if label.to}<span>{label.to}</span>{/if}
  </span>
{/if}

<style>
  /* As a video's badge: white on a dark badge over the picture, one line each. */
  .vsize {
    position: absolute; left: 3px; bottom: 3px; max-width: calc(100% - 6px); padding: 0 4px; border-radius: var(--radius-xs);
    display: flex; flex-direction: column; font-size: var(--fs-xs); line-height: var(--lh-snug); white-space: nowrap;
    background: rgba(0, 0, 0, 0.55); color: #fff; pointer-events: none;
  }
  .vsize > span { overflow: hidden; text-overflow: ellipsis; }
</style>
