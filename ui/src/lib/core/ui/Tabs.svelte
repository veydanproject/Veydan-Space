<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The parts of a page, one at a time: a row of words on the page's own
  background, no bar under them, the chosen one bold with a short mark. One look for «Аккаунт» and «Настройки чата» (ROO-259 item 8).
  On a phone the row is one line that scrolls, reaching the edges of the
  screen through the page's padding (`--tabs-bleed`, that padding at the
  sides; 16 by default), a clipped edge fading while there is more of the
  row on that side; the chosen tab is kept in view (`scrollTabs`). The arrows move along the
  tabs.
-->
<script lang="ts" generics="T extends string">
  import { tick } from 'svelte';
  import { scrollTabs } from './scrollTabs';

  interface Props {
    tabs: { id: T; label: string }[];
    selected: T;
    onpick: (id: T) => void;
    label?: string;
    /** The tab is `<prefix>-tab-<id>` and names its panel `<prefix>-panel-<id>`. */
    idPrefix?: string;
    phone?: boolean;
  }
  let { tabs, selected, onpick, label, idPrefix, phone = false }: Props = $props();

  let row = $state<HTMLElement | null>(null);

  function key(e: KeyboardEvent) {
    if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
    e.preventDefault();
    const i = tabs.findIndex((x) => x.id === selected);
    onpick(tabs[(i + (e.key === 'ArrowRight' ? 1 : tabs.length - 1)) % tabs.length].id);
    void tick().then(() => row?.querySelector<HTMLElement>('[aria-selected="true"]')?.focus());
  }
</script>

<div class="tabs" class:m={phone} role="tablist" aria-label={label} tabindex="-1" bind:this={row} onkeydown={key} use:scrollTabs={{ selected, watch: tabs, fadeStart: true }}>
  {#each tabs as x (x.id)}
    <button
      type="button"
      role="tab"
      class="ctab"
      id={idPrefix ? `${idPrefix}-tab-${x.id}` : undefined}
      aria-selected={selected === x.id}
      aria-controls={idPrefix ? `${idPrefix}-panel-${x.id}` : undefined}
      tabindex={selected === x.id ? 0 : -1}
      onclick={() => onpick(x.id)}
    >{x.label}</button>
  {/each}
</div>

<style>
  /* The row scrolls and clips: 4px of room around the tabs for the keyboard's ring, given back by the margin. */
  .tabs { display: flex; gap: var(--sp-5); padding: var(--sp-1); margin: calc(-1 * var(--sp-1)); overflow-x: auto; scrollbar-width: none; }
  .tabs::-webkit-scrollbar { display: none; }
  .ctab {
    position: relative; flex-shrink: 0; min-height: var(--control-h-lg); padding: 0;
    border: 0; border-radius: var(--radius-sm); background: none;
    color: var(--text-2); font: inherit; font-size: var(--fs-base); font-weight: var(--fw-semibold); white-space: nowrap; cursor: pointer;
    transition: color var(--dur-fast);
  }
  .ctab:hover { color: var(--text); }
  .ctab[aria-selected='true'] { color: var(--accent-text); font-weight: var(--fw-bold); }
  /* The short mark under the chosen word. */
  .ctab[aria-selected='true']::after { content: ''; position: absolute; left: 0; right: 0; bottom: var(--sp-1); height: 3px; border-radius: 3px; background: var(--accent); }
  .tabs:global(.fade-end) { -webkit-mask-image: linear-gradient(to right, black 85%, transparent); mask-image: linear-gradient(to right, black 85%, transparent); }
  .tabs:global(.fade-start) { -webkit-mask-image: linear-gradient(to left, black 85%, transparent); mask-image: linear-gradient(to left, black 85%, transparent); }
  .tabs:global(.fade-start.fade-end) {
    -webkit-mask-image: linear-gradient(to right, transparent, black 15%, black 85%, transparent);
    mask-image: linear-gradient(to right, transparent, black 15%, black 85%, transparent);
  }
  .m { margin: calc(-1 * var(--sp-1)) calc(-1 * var(--tabs-bleed, var(--sp-4))); padding: var(--sp-1) var(--sp-4); }
  .m .ctab { min-height: var(--control-h-lg); font-size: var(--fs-body); }
</style>
