<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The bottom row of «Обрезка»: a quarter turn clockwise, and «Сбросить»,
  which gives back the whole picture unturned (off when it already is).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';

  interface Props {
    canReset: boolean;
    onrotate: () => void;
    onreset: () => void;
  }
  let { canReset, onrotate, onreset }: Props = $props();
</script>

<!-- DS-STUB: the crop row of the picture editor over a photo -->
<div class="bar">
  <button type="button" class="icon" aria-label={$t('imged_rotate')} title={$t('imged_rotate')} onclick={onrotate}>
    <Icon name="rotate-cw" size={22} />
  </button>
  <button type="button" class="text" disabled={!canReset} onclick={onreset}>{$t('imged_crop_reset')}</button>
</div>

<style>
  .bar { display: flex; align-items: center; justify-content: center; gap: var(--sp-3); padding: var(--sp-1) var(--sp-3); }
  button { font: inherit; color: #fff; cursor: pointer; border: none; background: none; }
  button:disabled { opacity: 0.35; cursor: default; }
  button:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  .icon { width: 44px; height: 44px; padding: 0; border-radius: 50%; display: inline-flex; align-items: center; justify-content: center; }
  .text { min-height: 44px; padding: 0 var(--sp-3); border-radius: var(--radius-pill); font-size: var(--fs-base); font-weight: var(--fw-semibold); }
  .icon:hover, .text:hover:not(:disabled) { background: rgba(255, 255, 255, 0.12); }
  .icon:active { transform: scale(0.97); }
  @media (prefers-reduced-motion: reduce) { .icon:active { transform: none; } }
</style>
