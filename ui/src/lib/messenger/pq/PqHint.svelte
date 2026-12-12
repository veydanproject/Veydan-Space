<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  A small sign of the protection (the shield of a chat, the open lock of a message) that explains itself
  on a touch: a tap opens the line under it, a second tap, Esc, a tap elsewhere or a scroll closes it.
  A button, so the keyboard and a screen reader reach it; a computer keeps its tooltip (`title`) too.
-->
<script lang="ts">
  import type { Snippet } from 'svelte';
  import { portal } from '$lib/core/ui/portal';

  interface Props {
    /** The explanation: the button's name and the text of the line. */
    text: string;
    class?: string;
    children: Snippet;
  }
  let { text, class: cls = '', children }: Props = $props();

  const id = $props.id();
  let btn: HTMLButtonElement | undefined = $state();
  let open = $state(false);
  let pos = $state({ top: 0, left: 0, ax: 0 });

  const EDGE = 8;
  const WIDTH = 280;

  function toggle(e: MouseEvent) {
    // The mark stands in a header and in a bubble that have their own press: this one is only its own.
    e.stopPropagation();
    e.preventDefault();
    if (open) { open = false; return; }
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    const w = Math.min(WIDTH, window.innerWidth - 2 * EDGE);
    const left = Math.max(EDGE, Math.min(r.left + r.width / 2 - w / 2, window.innerWidth - EDGE - w));
    pos = { top: r.bottom + 8, left, ax: r.left + r.width / 2 - left };
    open = true;
  }

  $effect(() => {
    if (!open) return;
    const close = () => (open = false);
    const outside = (e: Event) => { if (!btn?.contains(e.target as Node)) open = false; };
    const esc = (e: KeyboardEvent) => { if (e.key === 'Escape') { e.stopPropagation(); open = false; btn?.focus(); } };
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('keydown', esc, true);
    window.addEventListener('scroll', close, true);
    window.addEventListener('resize', close);
    return () => {
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('keydown', esc, true);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('resize', close);
    };
  });
</script>

<button bind:this={btn} type="button" class="hint {cls}" title={text} aria-label={text} aria-expanded={open} aria-controls={open ? id : undefined} onclick={toggle}>
  {@render children()}
</button>
{#if open}
  <!-- DS-STUB: the design system has no pattern for a one-line explanation opened by a tap on a small sign; it borrows the note of TermHint. -->
  <span {id} class="note" role="note" use:portal style:top="{pos.top}px" style:left="{pos.left}px" style:--ax="{pos.ax}px">{text}</span>
{/if}

<style>
  .hint {
    display: inline-flex; align-items: center; justify-content: center; padding: 0; margin: 0; border: none; background: none;
    color: inherit; font: inherit; cursor: help; border-radius: var(--radius-pill);
  }
  .hint:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  /* A finger needs more than 14 px: the area grows, the sign stays the size it was. */
  @media (pointer: coarse) {
    .hint { position: relative; }
    .hint::after { content: ''; position: absolute; inset: -10px; }
  }
  .note {
    position: fixed; width: 280px; max-width: calc(100vw - 16px); z-index: var(--z-popover); box-sizing: border-box;
    padding: var(--sp-3); border-radius: var(--radius-md); border: 1px solid var(--accent-border); background: var(--glass-bg-raised);
    -webkit-backdrop-filter: var(--glass-filter); backdrop-filter: var(--glass-filter); box-shadow: var(--shadow-lg);
    font-size: var(--fs-sm); font-weight: var(--fw-medium); line-height: var(--lh-snug); color: var(--text-2); text-align: left; white-space: normal;
  }
  .note::before {
    content: ''; position: absolute; top: -6px; left: calc(var(--ax) - 5px); width: 10px; height: 10px; transform: rotate(45deg);
    background: var(--glass-bg-raised); border-left: 1px solid var(--accent-border); border-top: 1px solid var(--accent-border);
  }
</style>
