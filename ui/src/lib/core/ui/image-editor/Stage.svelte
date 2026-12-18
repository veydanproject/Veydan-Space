<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The picture of the editor on the screen, and the hand on it. One canvas
  fills the stage at the screen's density (twice at most: more costs memory
  and shows nothing); it is drawn in the next frame only when something
  changed. The picture fits the stage, and the user's zoom lies over the fit.

  The pointers go to the hand of the tab: drawHand.ts in «Рисунок» (texts
  are shown and cannot be touched), textHand.ts in «Текст», cropHand in
  «Обрезка». In «Обрезка» the stage shows the whole picture as it is turned,
  fitted with room for the handles and never zoomed, the frame of the kept
  part over it (CropFrame.svelte).
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { anchored, clampView, FIT, type View } from '$lib/core/ui/zoom';
  import CropFrame from './CropFrame.svelte';
  import TextFrame from './TextFrame.svelte';
  import { CROP_PAD, CROP_PAD_TOUCH, cropKeyed, cropLeast, frameRect, whole } from './crop';
  import { CropHand, type CropProps } from './cropHand.svelte';
  import { DrawHand, type DrawProps } from './drawHand';
  import { fit, fromOut, toOut } from './geometry';
  import type { PointerIn, WheelIn } from './gestures';
  import { freeCanvas } from './layers';
  import { cropTo, outSize } from './model';
  import { drawOut } from './paint';
  import type { Hand, Place, StageCtx, ViewAction } from './stage';
  import { TextHand, type TextProps } from './textHand';
  import { TEXT_SCREEN_PX } from './tools';
  import type { Doc, Point } from './types';

  interface Props extends DrawProps, TextProps, CropProps {
    /** The document shown: the history's, or the one of a gesture under way. */
    doc: Doc;
    mode: 'draw' | 'text' | 'crop';
    onremove: (id: number) => void;
  }
  const p: Props = $props();

  /** Air around the picture as it fits. */
  const PAD = 12;

  let box: HTMLDivElement;
  let canvas: HTMLCanvasElement;
  let w = $state(0);
  let h = $state(0);
  let dpr = 1;
  let view = $state<View>(FIT);
  /** The view a two-finger move or a drag started from. */
  let v0: View = FIT;
  let panning = $state(false);
  let cursor = $state('crosshair');
  let raf = 0;
  /** The stage's corner on the page, taken when a pointer goes down. */
  let origin: Point = { x: 0, y: 0 };

  const cropping = $derived(p.mode === 'crop');
  /** What is drawn: the picture that leaves, or in «Обрезка» the whole of it turned. */
  const drawn = $derived(cropping ? whole(p.doc) : p.doc);
  // Numbers, not an object: a stroke makes a new document, and a new object of
  // the same size would count as another picture and reset the view.
  const outW = $derived(outSize(drawn).w);
  const outH = $derived(outSize(drawn).h);
  const out = $derived({ w: outW, h: outH });
  const cropPad = typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches ? CROP_PAD_TOUCH : CROP_PAD;
  const f = $derived(fit(out, { w, h }, cropping ? cropPad : PAD));
  const pic = $derived({ w: out.w * f.scale, h: out.h * f.scale });

  /** Where the picture shown lies on the stage: `stage = out * scale + (x, y)`; no zoom in «Обрезка». */
  function place(): Place {
    if (cropping) return { scale: f.scale, x: f.x, y: f.y };
    const s = view.scale;
    return { scale: f.scale * s, x: w / 2 + (f.x - w / 2) * s + view.x, y: h / 2 + (f.y - h / 2) * s + view.y };
  }

  const rel = (q: Point): Point => ({ x: q.x - w / 2, y: q.y - h / 2 });

  const ctx: StageCtx = {
    get doc() { return p.doc; },
    place,
    toSource(q, pl) {
      const s = fromOut(drawn, { x: (q.x - pl.x) / pl.scale, y: (q.y - pl.y) / pl.scale });
      return q.p === undefined ? s : { ...s, p: q.p };
    },
    toStage(q, pl) {
      const o = toOut(drawn, q);
      return { x: o.x * pl.scale + pl.x, y: o.y * pl.scale + pl.y };
    },
    inside(q) {
      const pl = place();
      const x = (q.x - pl.x) / pl.scale;
      const y = (q.y - pl.y) / pl.scale;
      return x >= 0 && y >= 0 && x <= outW && y <= outH;
    },
    roomFor: (px, pl) => (Math.min(outW * pl.scale, w) * 0.9 * TEXT_SCREEN_PX) / px,
    view(a: ViewAction) {
      if (a.type === 'view-start') {
        v0 = view;
        panning = true;
      } else if (a.type === 'view') view = anchored(v0, v0.scale * a.scale, rel(a.from), rel(a.to), pic, { w, h });
      else view = anchored(view, view.scale * a.factor, rel(a.at), rel(a.at), pic, { w, h });
    },
    capture(id) {
      try { canvas.setPointerCapture(id); } catch { /* the pointer is already gone */ }
    },
    invalidate,
  };

  // The props object stays the same; the hands read its fields when they act, so they see the current ones.
  // svelte-ignore state_referenced_locally
  const drawHand = new DrawHand(ctx, p);
  // svelte-ignore state_referenced_locally
  const textHand = new TextHand(ctx, p);
  // svelte-ignore state_referenced_locally
  const cropHand = new CropHand(ctx, p);
  const hand: Hand = $derived(p.mode === 'text' ? textHand : cropping ? cropHand : drawHand);

  function frame() {
    raf = 0;
    const c = canvas?.getContext('2d');
    if (!c || !w || !h) return;
    c.setTransform(1, 0, 0, 1, 0, 0);
    c.clearRect(0, 0, canvas.width, canvas.height);
    const pl = place();
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    c.translate(pl.x, pl.y);
    drawOut(c, drawn, p.layers.photo, p.layers.shown(), pl.scale, { kit: p.kit, skip: p.hidden });
  }

  function invalidate() {
    if (!raf) raf = requestAnimationFrame(frame);
  }

  // The document, the view or the stage changed: the paint catches up, the frame follows.
  $effect(() => {
    p.layers.sync(drawn.items);
    void view;
    void f;
    void p.hidden;
    invalidate();
  });

  // Another crop or turn is another picture, and «Обрезка» shows another one: the view starts again from the fit.
  $effect(() => {
    void outW;
    void outH;
    void cropping;
    view = FIT;
  });

  function resize() {
    const r = box.getBoundingClientRect();
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    w = r.width;
    h = r.height;
    canvas.width = Math.max(1, Math.round(w * dpr));
    canvas.height = Math.max(1, Math.round(h * dpr));
    view = clampView(view, pic, { w, h });
    invalidate();
  }

  // ── The frames over the canvas ─────────────────────────────────────────────

  const textCorners = $derived(p.mode === 'text' ? textHand.frameCorners() : null);
  const cropRect = $derived(cropping && w ? frameRect(p.doc, place()) : null);

  function cropKey(e: KeyboardEvent) {
    const rect = cropKeyed(p.doc, e.key, e.shiftKey, cropLeast(f.scale));
    if (!rect) return;
    e.preventDefault();
    e.stopPropagation();
    const next = cropTo(p.doc, rect);
    if (next !== p.doc) p.ondoc(next);
  }

  // ── Pointers ───────────────────────────────────────────────────────────────

  function pin(e: PointerEvent, button = e.button): PointerIn {
    const kind = e.pointerType === 'pen' ? 'pen' : e.pointerType === 'touch' ? 'touch' : 'mouse';
    return { id: e.pointerId, kind, button, x: e.clientX - origin.x, y: e.clientY - origin.y, t: e.timeStamp, p: kind === 'pen' ? e.pressure : undefined };
  }

  function takeOrigin() {
    const r = canvas.getBoundingClientRect();
    origin = { x: r.left, y: r.top };
  }

  // Chromium on Android hands a touch that lands beside a control (the width
  // slider, a handle) to that control unless what lies under the finger answers
  // a tap itself: a stroke begun near the slider moved the slider. A listener
  // of click makes the canvas such a thing.
  function ownsTaps(node: HTMLElement) {
    const none = () => {};
    node.addEventListener('click', none);
    return { destroy: () => node.removeEventListener('click', none) };
  }

  function onDown(e: PointerEvent) {
    takeOrigin();
    if (e.button === 1) e.preventDefault(); // no autoscroll of the middle button
    hand.down(pin(e));
  }

  function onMove(e: PointerEvent) {
    const here = pin(e, -1);
    if (!hand.busy && e.pointerType === 'mouse') {
      takeOrigin();
      cursor = hand.cursorAt(pin(e, -1));
    }
    // Safari has the coalesced points only from 18.2; without them the event's own is the one point.
    const list = typeof e.getCoalescedEvents === 'function' ? e.getCoalescedEvents() : [];
    hand.move(here, list.length ? list.map((c) => pin(c, -1)) : [here]);
  }

  function onUp(e: PointerEvent) {
    hand.up(pin(e));
    if (!hand.busy) panning = false;
  }

  function onCancel(e: PointerEvent) {
    hand.cancel(pin(e));
    panning = false;
  }

  const handle = {
    pointerdown(e: PointerEvent) {
      e.stopPropagation();
      takeOrigin();
      try { (e.currentTarget as Element).setPointerCapture(e.pointerId); } catch { /* gone */ }
      textHand.handleDown(pin(e));
    },
    pointermove: (e: PointerEvent) => textHand.move(pin(e, -1)),
    pointerup: (e: PointerEvent) => textHand.up(pin(e)),
    pointercancel: (e: PointerEvent) => textHand.cancel(pin(e)),
  };

  const typing = (t: EventTarget | null) =>
    t instanceof HTMLElement && (t.isContentEditable || t.closest('input, textarea, select, button, [role="slider"]') !== null);

  function onKey(e: KeyboardEvent) {
    if (e.code !== 'Space' || typing(e.target)) return;
    e.preventDefault();
    drawHand.space = textHand.space = e.type === 'keydown';
  }

  onMount(() => {
    const ro = new ResizeObserver(resize);
    ro.observe(box);
    resize();
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      takeOrigin();
      const dy = e.deltaY * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? h : 1);
      const wh: WheelIn = { x: e.clientX - origin.x, y: e.clientY - origin.y, dy, ctrl: e.ctrlKey };
      hand.wheel(wh);
    };
    canvas.addEventListener('wheel', wheel, { passive: false });
    return () => {
      ro.disconnect();
      canvas.removeEventListener('wheel', wheel);
      drawHand.destroy();
      textHand.destroy();
      cropHand.destroy();
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
      freeCanvas(canvas);
    };
  });
</script>

<svelte:window onkeydown={onKey} onkeyup={onKey} onblur={() => (drawHand.space = textHand.space = false)} />

<div class="stage" bind:this={box}>
  <canvas
    bind:this={canvas}
    use:ownsTaps
    class:pan={panning}
    style:cursor={panning ? null : p.mode === 'draw' ? 'crosshair' : cursor}
    onpointerdown={onDown}
    onpointermove={onMove}
    onpointerup={onUp}
    onpointercancel={onCancel}
    oncontextmenu={(e) => e.preventDefault()}
  ></canvas>
  {#if textCorners && p.selected !== null}
    {@const id = p.selected}
    <TextFrame corners={textCorners} ondelete={() => p.onremove(id)} onhandle={handle} onnudge={(k, a) => textHand.nudge(k, a)} />
  {/if}
  {#if cropRect}
    <CropFrame rect={cropRect} pic={{ x: f.x, y: f.y, w: pic.w, h: pic.h }} grid={cropHand.held !== null} onkey={cropKey} />
  {/if}
</div>

<style>
  .stage { position: relative; flex: 1; min-height: 0; overflow: hidden; touch-action: none; }
  canvas {
    position: absolute; inset: 0; width: 100%; height: 100%; display: block;
    touch-action: none; user-select: none; -webkit-user-select: none; -webkit-touch-callout: none;
  }
  canvas.pan { cursor: grabbing; }
</style>
