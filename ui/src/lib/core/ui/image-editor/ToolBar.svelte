<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The tools of the picture editor's tab: the colour (a dot that opens the row
  of colours), then the five inks of «Рисунок» (the one in hand is lit) or the
  style of «Текст».
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import TextStyleButton from './TextStyleButton.svelte';
  import { INKS, inkHasColor } from './tools';
  import type { Ink, TextStyle } from './types';

  interface Props {
    /** «Рисунок»: the colour and the inks; «Текст»: the colour and the style. */
    mode: 'draw' | 'text';
    ink: Ink;
    color: string;
    colorsOpen: boolean;
    style: TextStyle;
    onink: (ink: Ink) => void;
    oncolors: () => void;
    onstyle: () => void;
  }
  let { mode, ink, color, colorsOpen, style, onink, oncolors, onstyle }: Props = $props();
</script>

<!-- DS-STUB: a strip of drawing tools over a photo — the design system has no tool strip -->
<div class="tools" role="toolbar" aria-label={$t(mode === 'draw' ? 'imged_tab_draw' : 'imged_tab_text')}>
  <button
    type="button"
    class="tool color"
    disabled={mode === 'draw' && !inkHasColor(ink)}
    aria-expanded={colorsOpen}
    aria-label={$t('imged_color')}
    title={$t('imged_color')}
    onclick={oncolors}
  ><span class="dot" style:background={color}></span></button>
  {#if mode === 'text'}
    <TextStyleButton {style} onclick={onstyle} />
  {:else}
  {#each INKS as it (it.ink)}
    <button
      type="button"
      class="tool"
      class:on={it.ink === ink}
      aria-pressed={it.ink === ink}
      aria-label={$t(it.label)}
      title={$t(it.label)}
      onclick={() => onink(it.ink)}
    ><Icon name={it.icon} size={22} /></button>
  {/each}
  {/if}
</div>

<style>
  .tools { display: flex; justify-content: center; align-items: center; gap: var(--sp-1); padding: var(--sp-1) var(--sp-3); }
  .tool {
    width: 44px; height: 44px; padding: 0; border: none; border-radius: 50%; background: none; color: rgba(255, 255, 255, 0.78);
    display: inline-flex; align-items: center; justify-content: center; cursor: pointer;
    transition: background-color var(--dur-fast) var(--ease, ease), color var(--dur-fast) var(--ease, ease), transform var(--dur-fast) var(--ease, ease);
  }
  .tool:hover:not(:disabled) { background: rgba(255, 255, 255, 0.12); color: #fff; }
  .tool.on { background: rgba(255, 255, 255, 0.2); color: #fff; }
  .tool:active:not(:disabled) { transform: scale(0.97); transition-duration: var(--dur-press); }
  .tool:disabled { opacity: 0.35; cursor: default; }
  .tool:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  .dot { width: 22px; height: 22px; border-radius: 50%; border: 2px solid #fff; box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.3); }
  @media (prefers-reduced-motion: reduce) { .tool { transition: none; } }
</style>
