<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The files picked for a post or a comment, above the composer (the
  composer's `attachments`), as a chat's tray: a picture as a small
  square of itself, any other file with its icon and name, each with a
  way to take it out; the words typed go as their caption. At the end of
  the row, while a photo waits, the level its photos go at («SD · HD ·
  Full», SD at every new sending), as a chat's tray has it; a video says
  what it becomes at that level, a photo made smaller the exact size of
  what is sent. Below it, what it tells of them (a photo that goes as a
  file).
-->
<script lang="ts">
  import { t, locale, localeTag } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { bytes, PhotoQualityPicker } from '$lib/messenger/seams/shared';
  import PickedNotes from './PickedNotes.svelte';
  import PickedPhotoSize from './PickedPhotoSize.svelte';
  import PickedVideoSize from './PickedVideoSize.svelte';
  import { pickedIcon, type Picked } from './picked.svelte';

  let { picked }: { picked: Picked } = $props();
</script>

<div class="tray-row">
<div class="tray">
  {#each picked.files as p (p.key)}
    {@const preview = picked.previews[p.path]}
    {@const photo = picked.photoWords(p, (n) => bytes(n, localeTag($locale)))}
    <div class="pick" class:picture={!!preview} title={photo ? `${p.name} · ${photo.line}` : p.name}>
      {#if preview}<img src={preview} alt={p.name} draggable="false" onerror={() => picked.failed(p.path)} />
      {:else}<Icon name={pickedIcon(p.name)} size={20} /><span class="pick-name">{p.name}</span>{/if}
      <PickedVideoSize {picked} file={p} />
      <PickedPhotoSize {picked} file={p} />
      <button class="unpick" tabindex="-1" onpointerdown={(e) => e.preventDefault()} onmousedown={(e) => e.preventDefault()} onclick={() => picked.remove(p.key)}
        aria-label={$t('msg_attach_remove')} title={$t('msg_attach_remove')}><Icon name="x" size={12} /></button>
    </div>
  {/each}
</div>
{#if picked.pictures}<PhotoQualityPicker value={picked.quality} onpick={(q) => (picked.quality = q)} keepFocus videos={picked.videos} />{/if}
</div>
<PickedNotes {picked} />

<style>
  /* As ChatWindow's tray: small cards that scroll sideways, pictures as they look. */
  .tray-row { display: flex; align-items: center; gap: var(--sp-3); min-width: 0; }
  .tray { flex: 1; min-width: 0; display: flex; gap: var(--sp-2); overflow-x: auto; padding: 2px 0; }
  .pick {
    position: relative; flex-shrink: 0; width: 64px; height: 64px; border-radius: var(--radius-md); overflow: hidden;
    display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 4px; padding: 4px;
    background: var(--surface-2); border: 1px solid var(--border); color: var(--text-2);
  }
  .pick.picture { padding: 0; }
  .pick img { display: block; width: 100%; height: 100%; object-fit: cover; user-select: none; }
  .pick-name { max-width: 100%; font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  /* A video with no picture and its size: the icon over the badge; the name stays in the title. */
  .pick:not(.picture):has(:global(.vsize)) { justify-content: flex-start; padding-top: 8px; }
  .pick:not(.picture):has(:global(.vsize)) .pick-name { display: none; }
  .unpick {
    position: absolute; top: 3px; right: 3px; width: 20px; height: 20px; border: none; border-radius: 50%; padding: 0; cursor: pointer;
    display: inline-flex; align-items: center; justify-content: center; background: rgba(0, 0, 0, 0.55); color: #fff;
  }
  @media (pointer: coarse) { .pick { width: 72px; height: 72px; } .unpick { width: 24px; height: 24px; } }
</style>
