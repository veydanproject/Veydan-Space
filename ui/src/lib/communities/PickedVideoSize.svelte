<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  What a picked video of a channel's tray becomes at the level of its
  sending, as a chat's strip says it (ChatWindow's `.pick-size`): its size,
  and what it comes out as when it is compressed («212 МБ → ≈ 8 МБ»), or a
  quiet «без сжатия» where this device sends videos as they are. A badge on
  the tile's lower edge, laid over its picture; nothing while the plan is
  asked (the tray tells no size of its other files).
-->
<script lang="ts">
  import { t, locale, localeTag } from '$lib/core/i18n';
  import { bytes, planLabel } from '$lib/messenger/seams/shared';
  import type { Picked, PickedFile } from './picked.svelte';

  let { picked, file }: { picked: Picked; file: PickedFile } = $props();

  const asked = $derived(picked.planOf(file));
  const label = $derived(asked?.plan ? planLabel(asked.plan, asked.quality, 0, (n) => bytes(n, localeTag($locale))) : null);
  const note = $derived(label?.uncompressed ? $t('msg_video_not_compressed') : '');
</script>

{#if label?.size}
  <span class="vsize" title={[label.line, note ? $t('msg_video_not_compressed_hint') : ''].filter(Boolean).join(' · ')}>
    <span>{label.size}</span>{#if label.to}<span>{label.to}</span>{:else if note}<span class="note">{note}</span>{/if}
  </span>
{/if}

<style>
  /* As a chat's `.pick-size`: white on a dark badge over the picture, one line each. */
  .vsize {
    position: absolute; left: 3px; bottom: 3px; max-width: calc(100% - 6px); padding: 0 4px; border-radius: var(--radius-xs);
    display: flex; flex-direction: column; font-size: var(--fs-xs); line-height: var(--lh-snug); white-space: nowrap;
    background: rgba(0, 0, 0, 0.55); color: #fff; pointer-events: none;
  }
  .vsize > span { overflow: hidden; text-overflow: ellipsis; }
  .note { opacity: 0.8; }
</style>
