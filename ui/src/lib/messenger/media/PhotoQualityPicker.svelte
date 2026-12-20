<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The level the photos of one sending go at: «SD · HD · Full», one segmented
  control (`.seg` of base.css), a radio group with its label; each option
  says what it means in its title. Shared by the bar of the gallery panel, the
  tray of a chat's composer and the tray of a channel's. `keepFocus`: a press
  leaves the focus where it is (the field of a composer keeps the keyboard of
  a phone up), as the tray's other buttons do; the arrows still move the choice.
  `videos`: a video the level governs is among the files (this device
  compresses videos), and the group is named for photos and videos.
-->
<script lang="ts">
  import { tick } from 'svelte';
  import { t } from '$lib/core/i18n';
  import { PHOTO_QUALITIES, type PhotoQuality } from './photoQuality';

  interface Props {
    value: PhotoQuality;
    onpick: (q: PhotoQuality) => void;
    keepFocus?: boolean;
    videos?: boolean;
  }
  let { value, onpick, keepFocus = false, videos = false }: Props = $props();

  let row = $state<HTMLElement | null>(null);

  const label = (q: PhotoQuality) => (q === 'sd' ? 'SD' : q === 'hd' ? 'HD' : $t('msg_photo_quality_full'));
  const hint = (q: PhotoQuality) => $t(q === 'sd' ? 'msg_photo_quality_sd_hint' : q === 'hd' ? 'msg_photo_quality_hd_hint' : 'msg_photo_quality_full_hint');

  /** The arrows move the choice, as in any radio group, and the focus follows it. */
  function key(e: KeyboardEvent) {
    const step = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0;
    if (!step) return;
    e.preventDefault();
    const i = PHOTO_QUALITIES.indexOf(value);
    onpick(PHOTO_QUALITIES[(i + step + PHOTO_QUALITIES.length) % PHOTO_QUALITIES.length]);
    void tick().then(() => row?.querySelector<HTMLElement>('[aria-checked="true"]')?.focus());
  }

  const hold = (e: Event) => { if (keepFocus) e.preventDefault(); };
</script>

<div class="seg quality" role="radiogroup" aria-label={$t(videos ? 'msg_quality_photo_video' : 'msg_photo_quality')} tabindex="-1" bind:this={row} onkeydown={key}>
  {#each PHOTO_QUALITIES as q (q)}
    <button
      type="button"
      class="seg-btn"
      class:active={value === q}
      role="radio"
      aria-checked={value === q}
      tabindex={value === q ? 0 : -1}
      title={hint(q)}
      onpointerdown={hold}
      onmousedown={hold}
      onclick={() => onpick(q)}
    >{label(q)}</button>
  {/each}
</div>

<style>
  /* Three short words side by side, as `.seg`: the gap a little smaller, it stands in a row of other things. */
  .quality { flex: none; gap: var(--sp-3); }
  .quality .seg-btn { min-width: 24px; justify-content: center; }
  .quality .seg-btn:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
</style>
