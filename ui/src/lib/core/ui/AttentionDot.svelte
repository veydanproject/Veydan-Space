<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  A dot at the corner of what it wraps (an icon, an avatar) while `on`: something waits behind the entry, with no number
  to count (the entry «Настройки» while a notice stands at the top of the settings, `ModuleDef.settingsNotice`). The
  ring takes the colour of the ground under it (`--dot-ring`), as the ring of a count on the bar does.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';

  let { on = false, children }: { on?: boolean; children: Snippet } = $props();
</script>

<span class="dot-host">
  {@render children()}
  <!-- DS-STUB: a dot of attention without a number — the design system has the count (`.count-pill`) alone; an accent dot of 8 in a ring of 2 at the corner. -->
  {#if on}<span class="attention-dot" aria-hidden="true"></span>{/if}
</span>

<style>
  .dot-host { position: relative; display: inline-flex; }
  .attention-dot {
    position: absolute; top: -2px; right: -2px; width: 8px; height: 8px; border-radius: 50%;
    background: var(--accent); box-shadow: 0 0 0 2px var(--dot-ring, var(--surface));
    pointer-events: none;
  }
</style>
