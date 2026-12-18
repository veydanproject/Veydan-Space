<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The tabs of the picture editor between ✕ and «Готово»: «Рисунок»,
  «Текст», «Обрезка». The arrows, Home and End move between them, as a
  tablist's keys do; the panel they control is the editor's middle.
-->
<script lang="ts" module>
  export type Tab = 'draw' | 'text' | 'crop';
</script>

<script lang="ts">
  import { t } from '$lib/core/i18n';

  interface Props {
    tab: Tab;
    onpick: (tab: Tab) => void;
  }
  let { tab, onpick }: Props = $props();

  const TABS: { id: Tab; label: 'imged_tab_draw' | 'imged_tab_text' | 'imged_tab_crop' }[] = [
    { id: 'draw', label: 'imged_tab_draw' },
    { id: 'text', label: 'imged_tab_text' },
    { id: 'crop', label: 'imged_tab_crop' },
  ];

  function onKey(e: KeyboardEvent) {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight' && e.key !== 'Home' && e.key !== 'End') return;
    e.preventDefault();
    const i = TABS.findIndex((x) => x.id === tab);
    const j = e.key === 'Home' ? 0 : e.key === 'End' ? TABS.length - 1 : (i + (e.key === 'ArrowRight' ? 1 : TABS.length - 1)) % TABS.length;
    onpick(TABS[j].id);
    document.getElementById(`imged-tab-${TABS[j].id}`)?.focus();
  }
</script>

<!-- DS-STUB: tabs on the dark stage of the editor — Tabs.svelte takes the colours of the theme -->
<div class="tabs" role="tablist" aria-label={$t('imged_title')} tabindex="-1" onkeydown={onKey}>
  {#each TABS as tb (tb.id)}
    <button
      type="button"
      role="tab"
      id="imged-tab-{tb.id}"
      class="tab"
      class:on={tab === tb.id}
      aria-selected={tab === tb.id}
      aria-controls="imged-panel"
      tabindex={tab === tb.id ? 0 : -1}
      onclick={() => onpick(tb.id)}
    >{$t(tb.label)}</button>
  {/each}
</div>

<style>
  /* The look of Tabs.svelte in white: words, the chosen one bold with a short mark under it. */
  .tabs { display: flex; gap: var(--sp-4); min-width: 0; }
  .tab {
    position: relative; min-height: 44px; padding: 0 var(--sp-1); border: none; background: none; cursor: pointer;
    font: inherit; font-size: var(--fs-base); color: rgba(255, 255, 255, 0.7); white-space: nowrap;
  }
  .tab.on { color: #fff; font-weight: var(--fw-bold); }
  .tab.on::after { content: ''; position: absolute; left: 25%; right: 25%; bottom: var(--sp-1); height: 3px; border-radius: var(--radius-pill); background: var(--accent); }
  .tab:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
</style>
