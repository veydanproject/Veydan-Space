<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The screen of the picture editor (platform-spec 6.3), the same on a phone
  and a computer: the picture in the middle, undo, redo and «Очистить всё»
  above, the tools of the tab below, then ✕, the tabs «Рисунок · Текст ·
  Обрезка» and «Готово». In «Рисунок» the width runs along the left edge; in
  «Текст» a tap adds a text and its words are typed in TextEntry over the
  dimmed picture (texts.svelte.ts keeps what the screen knows of them); in
  «Обрезка» the frame of the kept part lies over the whole picture, with a
  quarter turn and «Сбросить» under it. The host (ImageEditorHost.svelte)
  puts the screen over the app and owns the way back; this screen keeps the
  history of the document, loads the picture and the font, and writes the
  file. With nothing done, «Готово» hands the source back untouched.
-->
<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { confirmState } from '$lib/core/ui/confirm.svelte';
  import { toast } from '$lib/core/ui/toast.svelte';
  import ColorRow from './ColorRow.svelte';
  import CropBar from './CropBar.svelte';
  import EditorTabs, { type Tab } from './EditorTabs.svelte';
  import Stage from './Stage.svelte';
  import TextEntry from './TextEntry.svelte';
  import ToolBar from './ToolBar.svelte';
  import WidthSlider from './WidthSlider.svelte';
  import { canvasBlob, JPEG_QUALITY } from './export';
  import { fontReady, loadTextKit } from './fonts';
  import { freeCanvas, Layers } from './layers';
  import { addItem, canRedo, canUndo, clearItems, commit, isEmpty, newDoc, redo, resetFrame, start, turnBy, undo } from './model';
  import { loadPhoto, resultOf } from './source';
  import type { TextKit } from './text';
  import { Texts } from './texts.svelte';
  import { INK_WIDTH, inkHasColor, last } from './tools';
  import type { Doc, History, ImageEditorProps, Ink, Size, Stroke } from './types';

  let { source, ondone, oncancel, ondirty }: ImageEditorProps = $props();

  let layers = $state.raw<Layers | null>(null);
  let kit = $state.raw<TextKit | null>(null);
  let history = $state.raw<History | null>(null);
  /** The document of a gesture on a text or the frame while it runs; not a step yet. */
  let transient = $state.raw<Doc | null>(null);
  let natural: Size = { w: 0, h: 0 };
  let tab = $state<Tab>('draw');
  let ink = $state<Ink>(last.ink);
  let color = $state(last.color);
  let width = $state(last.width);
  let entry = $state<TextEntry | null>(null);
  let colorsOpen = $state(false);
  let busy = $state(false);
  let gone = false;

  const doc = $derived(history?.now ?? null);
  const shown = $derived(transient ?? doc);
  const texts = new Texts({ get doc() { return doc; }, get shown() { return shown; }, step });
  const typing = $derived(texts.typing);

  // The choice is kept for the next picture.
  $effect(() => {
    last.ink = ink;
    last.color = color;
    last.width = width;
    last.textColor = texts.color;
    last.textStyle = texts.style;
  });

  $effect(() => {
    if (doc) ondirty?.(!isEmpty(doc) || typing !== null);
  });

  $effect(() => texts.prune());

  onMount(() => {
    Promise.all([loadPhoto(source.src), loadTextKit()]).then(
      ([loaded, k]) => {
        if (gone) return freeCanvas(loaded.photo);
        natural = loaded.natural;
        kit = k;
        layers = new Layers(loaded.photo);
        history = start(newDoc(layers.size));
      },
      () => {
        if (gone) return;
        toast.error($t('imged_failed_open'));
        oncancel();
      },
    );
  });

  onDestroy(() => {
    gone = true;
    layers?.destroy();
  });

  /** A step of the history; whatever a gesture showed is over. */
  function step(next: Doc) {
    if (!history) return;
    history = commit(history, next);
    transient = null;
  }

  function pickTab(next: Tab) {
    if (next === tab) return;
    entry?.commit();
    if (next !== 'text') texts.selected = null;
    colorsOpen = false;
    transient = null;
    tab = next;
  }

  function pickInk(next: Ink) {
    ink = next;
    if (!inkHasColor(next)) colorsOpen = false;
  }

  function stroke(s: Stroke) {
    if (history) step(addItem(history.now, s));
  }

  // ── History, done, keys ────────────────────────────────────────────────────

  const back = () => { if (history && !busy && !typing) history = undo(history); };
  const forth = () => { if (history && !busy && !typing) history = redo(history); };
  const clear = () => { if (history && !busy && !typing) step(clearItems(history.now)); };
  const rotate = () => { if (doc && !busy) step(turnBy(doc, 1)); };
  const reset = () => { if (doc && !busy) step(resetFrame(doc)); };

  async function done() {
    if (busy) return;
    // The words being typed are kept first, as their own ✓ would.
    entry?.commit();
    if (!layers || !kit || !doc) return;
    const lay = layers;
    const k = kit;
    const d = doc;
    busy = true;
    let canvas: HTMLCanvasElement | null = null;
    try {
      const result = await resultOf(d, source, natural, async (type) => {
        await fontReady(k.family);
        canvas = lay.exportCanvas(d, type, k);
        const blob = await canvasBlob(canvas, type, JPEG_QUALITY);
        return { blob, width: canvas.width, height: canvas.height };
      });
      if (!gone) ondone(result);
    } catch {
      if (!gone) toast.error($t('imged_failed_save'));
    } finally {
      freeCanvas(canvas);
      busy = false;
    }
  }

  const field = (t: EventTarget | null) =>
    t instanceof HTMLElement && (t.isContentEditable || t.closest('input:not([type=range]), textarea, select') !== null);

  function onKey(e: KeyboardEvent) {
    // The question «Discard changes?» has the keys while it is open; the typing has its own (TextEntry).
    if (e.defaultPrevented || confirmState.current || typing || field(e.target)) return;
    const mod = e.ctrlKey || e.metaKey;
    const key = e.key.toLowerCase();
    if (mod && key === 'z') {
      e.preventDefault();
      if (e.shiftKey) forth();
      else back();
    } else if (mod && key === 'y') {
      e.preventDefault();
      forth();
    } else if (mod && e.key === 'Enter') {
      e.preventDefault();
      void done();
    } else if ((e.key === 'Delete' || e.key === 'Backspace') && tab === 'text' && texts.selected !== null) {
      e.preventDefault();
      texts.remove(texts.selected);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      if (colorsOpen) colorsOpen = false;
      else if (texts.selected !== null) texts.selected = null;
      else oncancel();
    }
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="editor" class:typing={typing !== null}>
  <!-- DS-STUB: the bars of the picture editor over a photo — the design system has no editor chrome -->
  <header class="top">
    <button type="button" class="icon" disabled={!history || !canUndo(history)} aria-label={$t('imged_undo')} title={$t('imged_undo')} onclick={back}>
      <Icon name="undo" size={22} />
    </button>
    <button type="button" class="icon" disabled={!history || !canRedo(history)} aria-label={$t('imged_redo')} title={$t('imged_redo')} onclick={forth}>
      <Icon name="redo" size={22} />
    </button>
    <span class="grow"></span>
    <button type="button" class="text" disabled={!doc || doc.items.length === 0} onclick={clear}>{$t('imged_clear')}</button>
  </header>

  <div class="middle" id="imged-panel" role="tabpanel" aria-labelledby="imged-tab-{tab}">
    {#if layers && shown && kit}
      <Stage
        {layers}
        doc={shown}
        mode={tab}
        {ink}
        {color}
        {width}
        {kit}
        selected={texts.selected}
        hidden={typing?.id ?? null}
        oncommit={stroke}
        onselect={(id) => (texts.selected = id)}
        onadd={(at, size, angle, room) => texts.add(at, size, angle, room)}
        onedit={(id, room) => texts.edit(id, room)}
        onremove={(id) => texts.remove(id)}
        ontransient={(d) => (transient = d)}
        ondoc={step}
      />
      {#if tab === 'draw'}
        <WidthSlider value={width} shown={width * INK_WIDTH[ink]} color={inkHasColor(ink) ? color : null} onchange={(v) => (width = v)} />
      {:else if tab === 'text' && !texts.any && !typing}
        <p class="hint">{$t('imged_text_hint')}</p>
      {/if}
    {:else}
      <div class="wait"><span class="spin"><Icon name="loader" size={28} /></span></div>
    {/if}
  </div>

  <div class="tools">
    {#if tab === 'crop'}
      <CropBar canReset={!!doc && resetFrame(doc) !== doc} onrotate={rotate} onreset={reset} />
    {:else}
      {#if colorsOpen}
        <ColorRow
          value={tab === 'draw' ? color : (texts.sel?.color ?? texts.color)}
          onpick={(c) => { if (tab === 'draw') color = c; else texts.pickColor(c); colorsOpen = false; }}
        />
      {/if}
      <ToolBar
        mode={tab}
        {ink}
        color={tab === 'draw' ? color : (texts.sel?.color ?? texts.color)}
        style={texts.sel?.style ?? texts.style}
        {colorsOpen}
        onink={pickInk}
        oncolors={() => (colorsOpen = !colorsOpen)}
        onstyle={() => texts.stepStyle()}
      />
    {/if}
  </div>

  <footer class="bottom">
    <button type="button" class="icon" aria-label={$t('common_cancel')} title={$t('common_cancel')} onclick={oncancel}>
      <Icon name="x" size={22} />
    </button>
    <span class="grow"></span>
    <EditorTabs {tab} onpick={pickTab} />
    <span class="grow"></span>
    <button type="button" class="icon ok" disabled={!doc || busy} aria-busy={busy} aria-label={$t('imged_done')} title={$t('imged_done')} onclick={done}>
      {#if busy}<span class="spin"><Icon name="loader" size={22} /></span>{:else}<Icon name="check" size={22} />{/if}
    </button>
  </footer>

  {#if typing && kit}
    <TextEntry
      bind:this={entry}
      text={typing.text}
      color={typing.color}
      style={typing.style}
      room={texts.room}
      {kit}
      oncolor={(c) => texts.pickColor(c)}
      onstyle={() => texts.stepStyle()}
      oncommit={(words) => texts.typed(words)}
      oncancel={() => (texts.typing = null)}
    />
  {/if}
</div>

<style>
  .editor {
    position: absolute; inset: 0; display: flex; flex-direction: column; color: #fff;
    /* The host's stage, without its see-through: the app must not show under the bars. */
    background: rgb(6, 6, 10);
    padding: var(--sat, 0px) var(--sar, 0px) var(--sab, 0px) var(--sal, 0px);
    user-select: none; -webkit-user-select: none;
  }
  .top, .bottom { display: flex; align-items: center; gap: var(--sp-1); padding: var(--sp-2) var(--sp-3); }
  .grow { flex: 1; }
  .middle { position: relative; flex: 1; min-height: 0; display: flex; }
  .wait { flex: 1; display: flex; align-items: center; justify-content: center; }
  .tools { display: flex; flex-direction: column; gap: var(--sp-1); }
  /* While the words are typed the overlay has its own ✕, ✓, colours and style: the editor's bars step aside. */
  .typing > .top, .typing > .tools, .typing > .bottom { visibility: hidden; }
  .hint {
    position: absolute; left: 50%; bottom: var(--sp-6); transform: translateX(-50%); margin: 0; max-width: calc(100% - 2 * var(--sp-6));
    padding: var(--sp-1) var(--sp-3); border-radius: var(--radius-pill); background: rgba(0, 0, 0, 0.45);
    color: rgba(255, 255, 255, 0.85); font-size: var(--fs-sm); text-align: center; pointer-events: none;
  }
  button { font: inherit; color: #fff; cursor: pointer; }
  button:disabled { opacity: 0.35; cursor: default; }
  button:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  .icon {
    width: 44px; height: 44px; padding: 0; border: none; border-radius: 50%; background: none;
    display: inline-flex; align-items: center; justify-content: center;
    transition: background-color var(--dur-fast) var(--ease, ease), transform var(--dur-fast) var(--ease, ease);
  }
  .icon:hover:not(:disabled) { background: rgba(255, 255, 255, 0.12); }
  .icon:active:not(:disabled) { transform: scale(0.97); transition-duration: var(--dur-press); }
  .icon.ok { background: var(--accent); color: var(--on-accent); }
  .icon.ok:hover:not(:disabled) { background: var(--accent); filter: brightness(1.08); }
  .icon.ok:disabled { opacity: 0.6; }
  .text {
    min-height: 44px; padding: 0 var(--sp-3); border: none; border-radius: var(--radius-pill); background: none;
    font-size: var(--fs-base); font-weight: var(--fw-semibold);
  }
  .text:hover:not(:disabled) { background: rgba(255, 255, 255, 0.12); }
  @media (prefers-reduced-motion: reduce) { .icon { transition: none; } }
</style>
