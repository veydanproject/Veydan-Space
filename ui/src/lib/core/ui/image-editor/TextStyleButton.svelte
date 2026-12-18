<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The style of a text in one button that steps through them: letters alone,
  letters on a plate, letters with a line round them (the letters in a ring).
  Its name says the style it shows now.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { TEXT_STYLES } from './tools';
  import type { TextStyle } from './types';

  let { style, onclick }: { style: TextStyle; onclick: () => void } = $props();
  const cur = $derived(TEXT_STYLES.find((s) => s.style === style) ?? TEXT_STYLES[0]);
  const label = $derived(`${$t('imged_text_style')}: ${$t(cur.label)}`);
</script>

<!-- DS-STUB: a style switch over a photo — the design system has no such button -->
<button type="button" class="style" class:ring={style === 'outline'} aria-label={label} title={label} {onclick}>
  <Icon name={cur.icon} size={style === 'outline' ? 16 : 22} />
</button>

<style>
  .style {
    width: 44px; height: 44px; padding: 0; border: none; border-radius: 50%; background: none; color: #fff;
    display: inline-flex; align-items: center; justify-content: center; cursor: pointer;
    transition: background-color var(--dur-fast) var(--ease, ease), transform var(--dur-fast) var(--ease, ease);
  }
  .style:hover { background: rgba(255, 255, 255, 0.12); }
  .style:active { transform: scale(0.97); transition-duration: var(--dur-press); }
  .style:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  /* Outlined letters: the same letter in a ring. */
  .style.ring :global(svg) { box-sizing: content-box; padding: 2px; border: 1.5px solid currentColor; border-radius: 50%; }
  @media (prefers-reduced-motion: reduce) { .style { transition: none; } }
</style>
