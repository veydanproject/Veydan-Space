<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Typing the words of a text, over the dimmed picture rather than at the
  text's place, so the keyboard never covers what is typed: a field in the
  middle of what the keyboard leaves, in the text's font, colour and style,
  as wide as its longest line and as tall as its lines; the colours and the
  style just above the keyboard; ✕ gives up, ✓ (or Ctrl/Cmd+Enter, or a tap
  beside the field) keeps the words. The soft wraps of the field become real
  line breaks, so the picture shows the very lines that were typed.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { onKeyboard } from '$lib/core/mobile/keyboard';
  import ColorRow from './ColorRow.svelte';
  import TextStyleButton from './TextStyleButton.svelte';
  import { fontOf, LINE_HEIGHT, PLATE_PAD_X, PLATE_PAD_Y, readableOn, wrapLines, type TextKit } from './text';
  import { TEXT_SCREEN_PX } from './tools';
  import type { TextStyle } from './types';

  interface Props {
    text: string;
    color: string;
    style: TextStyle;
    kit: TextKit;
    /** How wide a line may be, in the field's pixels, for the text to fit across the picture. */
    room?: number;
    oncolor: (color: string) => void;
    onstyle: () => void;
    /** The words as the lines they were seen in; empty when nothing was typed. */
    oncommit: (text: string) => void;
    oncancel: () => void;
  }
  let { text, color, style, kit, room: most = Infinity, oncolor, onstyle, oncommit, oncancel }: Props = $props();

  const PX = TEXT_SCREEN_PX;
  // The words start as they were and are the field's own from then on.
  // svelte-ignore state_referenced_locally
  let value = $state(text);
  let area: HTMLTextAreaElement;
  let field: HTMLDivElement;
  let kb = $state(0);

  const on = $derived(readableOn(color));
  const padX = $derived(style === 'plate' ? PLATE_PAD_X * PX : 6);
  const padY = $derived(style === 'plate' ? PLATE_PAD_Y * PX : 2);
  // Outlined letters: a ring of shadows in the contrasting colour (no text stroke that every engine draws alike).
  const ring = (c: string, r: number) =>
    [0, 45, 90, 135, 180, 225, 270, 315].map((d) => `${(Math.cos((d * Math.PI) / 180) * r).toFixed(1)}px ${(Math.sin((d * Math.PI) / 180) * r).toFixed(1)}px 0 ${c}`).join(', ');
  const shadow = $derived(style === 'outline' ? ring(on, 2.2) : style === 'plain' && on === '#111111' ? '0 1px 6px rgba(0, 0, 0, 0.45)' : 'none');

  /** The field as wide as its longest line (up to the room there is) and as tall as its lines. */
  function fit() {
    if (!area || !field) return;
    const room = Math.max(80, Math.min(field.clientWidth - 48, 640, most + 2 * padX + 4));
    const widest = Math.max(PX * 0.6, ...value.split('\n').map((l) => kit.measure(l, PX)));
    area.style.width = `${Math.min(room, Math.ceil(widest + 2 * padX + 4))}px`;
    area.style.height = 'auto';
    area.style.height = `${area.scrollHeight}px`;
  }

  $effect(() => {
    void value;
    void style;
    fit();
  });

  /** Keeps the words: the lines as the field shows them, the blank lines at either end dropped. */
  export function commit() {
    const cs = getComputedStyle(area);
    const inner = area.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
    const lines = wrapLines(value, inner + 1, (s) => kit.measure(s, PX));
    while (lines.length && lines[0].trim() === '') lines.shift();
    while (lines.length && lines[lines.length - 1].trim() === '') lines.pop();
    oncommit(lines.join('\n'));
  }

  function onKey(e: KeyboardEvent) {
    // The editor's own keys (undo, delete, Escape) are not for the field.
    e.stopPropagation();
    if (e.key === 'Escape') {
      e.preventDefault();
      oncancel();
    } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      commit();
    }
  }

  onMount(() => {
    area.focus();
    area.setSelectionRange(value.length, value.length);
    fit();
    return onKeyboard((b) => (kb = b));
  });
</script>

<div class="entry" style:padding-bottom="{kb}px">
  <header class="top">
    <button type="button" class="icon" aria-label={$t('common_cancel')} title={$t('common_cancel')} onclick={oncancel}>
      <Icon name="x" size={22} />
    </button>
    <span class="grow"></span>
    <button type="button" class="icon ok" aria-label={$t('imged_done')} title={$t('imged_done')} onclick={commit}>
      <Icon name="check" size={22} />
    </button>
  </header>

  <!-- A tap beside the field keeps the words, as the ✓ does. -->
  <div class="field" bind:this={field} role="presentation" onpointerdown={(e) => { if (e.target === field) { e.preventDefault(); commit(); } }}>
    <textarea
      bind:this={area}
      bind:value
      rows="1"
      spellcheck="true"
      aria-label={$t('imged_text_placeholder')}
      placeholder={$t('imged_text_placeholder')}
      style:font={fontOf(PX, kit.family)}
      style:line-height={LINE_HEIGHT}
      style:color={style === 'plate' ? on : color}
      style:caret-color={style === 'plate' ? on : color}
      style:background={style === 'plate' ? color : 'transparent'}
      style:border-radius="{style === 'plate' ? 0.4 * PX : 0}px"
      style:padding="{padY}px {padX}px"
      style:text-shadow={shadow}
      onkeydown={onKey}
    ></textarea>
  </div>

  <!-- DS-STUB: the bar of colours and style above the keyboard — the design system has no such bar -->
  <div class="bar">
    <TextStyleButton {style} onclick={onstyle} />
    <ColorRow value={color} onpick={oncolor} small />
  </div>
</div>

<style>
  .entry {
    position: absolute; inset: 0; z-index: var(--z-sticky); display: flex; flex-direction: column;
    background: rgba(0, 0, 0, 0.55); color: #fff;
    padding-top: var(--sat, 0px); padding-left: var(--sal, 0px); padding-right: var(--sar, 0px);
  }
  .top { display: flex; align-items: center; padding: var(--sp-2) var(--sp-3); }
  .grow { flex: 1; }
  .field { flex: 1; min-height: 0; display: flex; align-items: center; justify-content: center; overflow: auto; padding: var(--sp-3); }
  textarea {
    box-sizing: border-box; max-width: 100%; min-height: 0; margin: auto; border: none; outline: none; resize: none; overflow: hidden;
    text-align: center; white-space: pre-wrap; overflow-wrap: break-word; box-shadow: none;
  }
  /* A field in focus gets a ring from base.css, and the light theme's rule for a field inside a dialog is stronger than any of ours: here the caret alone shows where the words go. */
  textarea:focus { box-shadow: none !important; border: none; outline: none; }
  textarea::placeholder { color: rgba(255, 255, 255, 0.45); text-shadow: none; }
  .bar { display: flex; align-items: center; justify-content: center; gap: var(--sp-1); padding: var(--sp-1) var(--sp-2) calc(var(--sp-2) + var(--sab, 0px)); }
  .icon {
    width: 44px; height: 44px; padding: 0; border: none; border-radius: 50%; background: none; color: #fff;
    display: inline-flex; align-items: center; justify-content: center; cursor: pointer;
  }
  .icon:hover { background: rgba(255, 255, 255, 0.12); }
  .icon.ok { background: var(--accent); color: var(--on-accent); }
  .icon:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
</style>
