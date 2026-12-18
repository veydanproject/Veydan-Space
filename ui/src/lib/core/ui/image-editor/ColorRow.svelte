<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The colours of the picture editor in one row: a tap picks one and closes the
  row. The chosen one has a ring.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import { COLORS } from './tools';

  /** `small`: closer and smaller swatches, for a row that shares its line with a button. */
  let { value, onpick, small = false }: { value: string; onpick: (color: string) => void; small?: boolean } = $props();
</script>

<!-- DS-STUB: a row of colour swatches over a photo — the design system has no colour picker -->
<div class="colors" class:small role="group" aria-label={$t('imged_color')}>
  {#each COLORS as c, i (c)}
    <button
      type="button"
      class="swatch"
      class:on={c === value}
      style:--swatch={c}
      aria-pressed={c === value}
      aria-label={`${$t('imged_color')} ${i + 1}`}
      title={`${$t('imged_color')} ${i + 1}`}
      onclick={() => onpick(c)}
    ></button>
  {/each}
</div>

<style>
  .colors { display: flex; justify-content: center; gap: var(--sp-2); padding: var(--sp-1) var(--sp-3); }
  .swatch {
    position: relative; width: 32px; height: 32px; padding: 0; border-radius: 50%; cursor: pointer;
    background: var(--swatch); border: 2px solid rgba(255, 255, 255, 0.7);
    transition: transform var(--dur-fast) var(--ease, ease);
  }
  /* The finger's zone is 44 although the swatch is 32. */
  .swatch::before { content: ''; position: absolute; inset: -6px; }
  .small { gap: var(--sp-1); padding: var(--sp-1) 0; }
  .small .swatch { width: 28px; height: 28px; }
  .small .swatch::before { inset: -4px -2px; }
  .swatch.on { box-shadow: 0 0 0 2px rgba(6, 6, 10, 0.95), 0 0 0 4px #fff; transform: scale(1.08); }
  .swatch:active { transform: scale(0.97); transition-duration: var(--dur-press); }
  .swatch:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 4px; }
  @media (prefers-reduced-motion: reduce) { .swatch { transition: none; } }
</style>
