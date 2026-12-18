<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The frame of the selected text, on the screen only (never in the file): a
  thin line round its turned box, a delete button at its top-left corner and
  a handle at its bottom-right that scales and turns the text about its
  centre. Both are real buttons, with names, that take the focus; the handle
  also answers the arrow keys (turn) and + / − (size).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import type { Point } from './types';

  interface Props {
    /** The corners of the box on the stage, clockwise from its top-left. */
    corners: [Point, Point, Point, Point];
    ondelete: () => void;
    onhandle: {
      pointerdown: (e: PointerEvent) => void;
      pointermove: (e: PointerEvent) => void;
      pointerup: (e: PointerEvent) => void;
      pointercancel: (e: PointerEvent) => void;
    };
    /** A key on the handle: scale by `factor`, turn by `angle` radians. */
    onnudge: (factor: number, angle: number) => void;
  }
  let { corners, ondelete, onhandle, onnudge }: Props = $props();

  const points = $derived(corners.map((c) => `${c.x},${c.y}`).join(' '));

  function key(e: KeyboardEvent) {
    const step: Record<string, [number, number]> = {
      ArrowLeft: [1, -Math.PI / 36],
      ArrowRight: [1, Math.PI / 36],
      ArrowUp: [1.1, 0],
      ArrowDown: [1 / 1.1, 0],
      '+': [1.1, 0],
      '=': [1.1, 0],
      '-': [1 / 1.1, 0],
    };
    const s = step[e.key];
    if (!s) return;
    e.preventDefault();
    e.stopPropagation();
    onnudge(s[0], s[1]);
  }
</script>

<!-- DS-STUB: the selection frame of a text over a photo — the design system has no transform frame -->
<svg class="frame" aria-hidden="true"><polygon {points} /></svg>
<button
  type="button"
  class="knob del"
  style:left="{corners[0].x}px"
  style:top="{corners[0].y}px"
  aria-label={$t('imged_text_delete')}
  title={$t('imged_text_delete')}
  onclick={ondelete}
><Icon name="trash-2" size={16} /></button>
<button
  type="button"
  class="knob turn"
  style:left="{corners[2].x}px"
  style:top="{corners[2].y}px"
  aria-label={$t('imged_rotate')}
  title={$t('imged_rotate')}
  onpointerdown={onhandle.pointerdown}
  onpointermove={onhandle.pointermove}
  onpointerup={onhandle.pointerup}
  onpointercancel={onhandle.pointercancel}
  onkeydown={key}
><Icon name="rotate-cw" size={16} /></button>

<style>
  .frame { position: absolute; inset: 0; width: 100%; height: 100%; pointer-events: none; overflow: visible; }
  polygon { fill: none; stroke: #fff; stroke-width: 1.5; stroke-dasharray: 6 4; filter: drop-shadow(0 0 1px rgba(0, 0, 0, 0.8)); }
  .knob {
    position: absolute; width: 28px; height: 28px; margin: -14px 0 0 -14px; padding: 0; border-radius: 50%;
    border: 1.5px solid rgba(0, 0, 0, 0.25); background: #fff; color: #111;
    display: inline-flex; align-items: center; justify-content: center; cursor: pointer; touch-action: none;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.45);
  }
  /* A finger's zone of 44 round a 28 knob. */
  .knob::before { content: ''; position: absolute; inset: -8px; border-radius: 50%; }
  .knob.turn { cursor: grab; }
  .knob:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
</style>
