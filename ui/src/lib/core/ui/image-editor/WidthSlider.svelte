<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The width of the line, upright along the left edge of the picture: a real
  range input turned on its side, so the arrows of a keyboard and a screen
  reader work it. While it is held, a dot beside it shows the line as wide as
  it will be on the screen.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import { WIDTH_MAX, WIDTH_MIN } from './tools';

  interface Props {
    value: number;
    /** How wide the dot is drawn, in CSS pixels (the width times the tool's own). */
    shown: number;
    /** The colour of the dot; none for a tool without one. */
    color: string | null;
    onchange: (v: number) => void;
  }
  let { value, shown, color, onchange }: Props = $props();
  let held = $state(false);
</script>

<!-- DS-STUB: an upright size slider over a photo — the design system has no slider -->
<div class="width">
  <input
    type="range"
    min={WIDTH_MIN}
    max={WIDTH_MAX}
    step="1"
    {value}
    aria-label={$t('imged_width')}
    title={$t('imged_width')}
    aria-orientation="vertical"
    oninput={(e) => onchange(Number(e.currentTarget.value))}
    onpointerdown={() => (held = true)}
    onpointerup={() => (held = false)}
    onpointercancel={() => (held = false)}
    onfocus={() => (held = true)}
    onblur={() => (held = false)}
  />
  <span
    class="dot"
    class:held
    class:hollow={!color}
    style:width="{Math.min(shown, 96)}px"
    style:height="{Math.min(shown, 96)}px"
    style:background={color ?? 'transparent'}
    aria-hidden="true"
  ></span>
</div>

<style>
  .width { position: absolute; left: calc(var(--sp-1) + var(--sal, 0px)); top: 50%; width: 44px; height: 200px; transform: translateY(-50%); z-index: 1; }
  input {
    position: absolute; left: 50%; top: 50%; width: 200px; height: 44px; margin: 0;
    transform: translate(-50%, -50%) rotate(-90deg);
    appearance: none; -webkit-appearance: none; background: transparent; cursor: pointer; touch-action: none;
    /* The fields of base.css and mobile.css are glass with a border and a height of their own. */
    padding: 0; border: none; border-radius: 0; box-shadow: none; min-height: 0;
  }
  input::-webkit-slider-runnable-track { height: 4px; border-radius: var(--radius-pill); background: rgba(255, 255, 255, 0.45); }
  input::-moz-range-track { height: 4px; border-radius: var(--radius-pill); background: rgba(255, 255, 255, 0.45); }
  input::-webkit-slider-thumb {
    -webkit-appearance: none; appearance: none; width: 22px; height: 22px; margin-top: -9px; border-radius: 50%;
    background: #fff; box-shadow: 0 1px 4px rgba(0, 0, 0, 0.5); border: none;
  }
  input::-moz-range-thumb { width: 22px; height: 22px; border-radius: 50%; background: #fff; box-shadow: 0 1px 4px rgba(0, 0, 0, 0.5); border: none; }
  input:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; border-radius: var(--radius-pill); }
  .dot {
    position: absolute; left: calc(100% + var(--sp-4)); top: 50%; transform: translateY(-50%); border-radius: 50%;
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.35), 0 1px 6px rgba(0, 0, 0, 0.4);
    opacity: 0; pointer-events: none; transition: opacity var(--dur-fast) var(--ease, ease);
  }
  .dot.hollow { border: 2px solid #fff; }
  .dot.held { opacity: 1; }
  @media (prefers-reduced-motion: reduce) { .dot { transition: none; } }
</style>
