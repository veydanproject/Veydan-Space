<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The frame of the kept part over the whole picture in «Обрезка»: the rest
  dimmed, a thin line round it, thicker marks at the corners and the middles
  of the sides (where a finger takes it), the thirds while a finger is down.
  It lets every pointer through to the stage, which owns them. The frame
  itself takes the focus and the keys: the arrows move it as seen, Shift with
  an arrow moves its bottom-right corner (crop.ts, cropKeyed).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import type { Rect } from './types';

  interface Props {
    /** The kept part on the stage, in CSS pixels. */
    rect: Rect;
    /** The whole picture on the stage: only it is dimmed, the stage round it stays as it is. */
    pic: Rect;
    /** A finger holds the frame: the grid of thirds shows. */
    grid: boolean;
    onkey: (e: KeyboardEvent) => void;
  }
  let { rect, pic, grid, onkey }: Props = $props();
</script>

<div class="dim" style:left="{pic.x}px" style:top="{pic.y}px" style:width="{pic.w}px" style:height="{pic.h}px">
  <div class="hole" style:left="{rect.x - pic.x}px" style:top="{rect.y - pic.y}px" style:width="{rect.w}px" style:height="{rect.h}px"></div>
</div>

<!-- DS-STUB: the crop frame over a photo — the design system has no cropper -->
<!-- A widget of its own, worked by the arrows (role application lets them through a screen reader): -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  class="frame"
  role="application"
  tabindex="0"
  aria-label={$t('imged_tab_crop')}
  style:left="{rect.x}px"
  style:top="{rect.y}px"
  style:width="{rect.w}px"
  style:height="{rect.h}px"
  onkeydown={onkey}
>
  {#if grid}
    <span class="third v" style:left="33.333%"></span>
    <span class="third v" style:left="66.667%"></span>
    <span class="third h" style:top="33.333%"></span>
    <span class="third h" style:top="66.667%"></span>
  {/if}
  <span class="corner nw"></span><span class="corner ne"></span><span class="corner sw"></span><span class="corner se"></span>
  <span class="side n"></span><span class="side s"></span><span class="side e"></span><span class="side w"></span>
</div>

<style>
  .frame {
    position: absolute; box-sizing: border-box; pointer-events: none; outline: none;
    border: 1px solid rgba(255, 255, 255, 0.9);
  }
  /* The picture round the kept part dimmed: the shadow of the hole, clipped to the picture. */
  .dim { position: absolute; overflow: hidden; pointer-events: none; }
  .hole { position: absolute; box-shadow: 0 0 0 100vmax rgba(0, 0, 0, 0.55); }
  .frame:focus-visible { border-color: var(--focus-ring); }
  .third { position: absolute; background: rgba(255, 255, 255, 0.45); }
  .third.v { top: 0; bottom: 0; width: 1px; }
  .third.h { left: 0; right: 0; height: 1px; }
  .corner { position: absolute; width: 20px; height: 20px; border: 0 solid #fff; }
  .corner.nw { left: -4px; top: -4px; border-left-width: 4px; border-top-width: 4px; }
  .corner.ne { right: -4px; top: -4px; border-right-width: 4px; border-top-width: 4px; }
  .corner.sw { left: -4px; bottom: -4px; border-left-width: 4px; border-bottom-width: 4px; }
  .corner.se { right: -4px; bottom: -4px; border-right-width: 4px; border-bottom-width: 4px; }
  .side { position: absolute; background: #fff; border-radius: 2px; }
  .side.n, .side.s { left: calc(50% - 10px); width: 20px; height: 4px; }
  .side.n { top: -4px; }
  .side.s { bottom: -4px; }
  .side.e, .side.w { top: calc(50% - 10px); width: 4px; height: 20px; }
  .side.e { right: -4px; }
  .side.w { left: -4px; }
</style>
