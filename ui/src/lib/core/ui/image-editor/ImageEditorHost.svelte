<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Shows the picture editor (`imageEditor.open`, editor.svelte.ts) over the whole
  app; each shell mounts it once. The screen itself is loaded on the first
  open, so a product that never edits a picture never loads it. The stage is
  dark like the media viewer's: a picture is judged on a dark ground. Escape is
  the screen's business (it may be typing a text), not the host's.
-->
<script lang="ts">
  import { onDestroy, type Component } from 'svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { portal } from '$lib/core/portal';
  import { layer } from '$lib/core/ui/layer';
  import { toast } from '$lib/core/ui/toast.svelte';
  import { imageEditor } from './editor.svelte';
  import type { ImageEditorProps } from './types';

  let Screen = $state<Component<ImageEditorProps> | null>(null);
  let loading = false;

  $effect(() => {
    if (!imageEditor.current || Screen || loading) return;
    loading = true;
    import('./ImageEditor.svelte').then(
      (m) => { Screen = m.default as Component<ImageEditorProps>; loading = false; },
      () => { loading = false; toast.error($t('imged_failed_open')); void imageEditor.abort(); },
    );
  });

  // The app locks: the host goes, and whoever waits for the picture gets nothing.
  onDestroy(() => imageEditor.dismiss());
</script>

{#if imageEditor.current}
  <div class="stage" use:portal use:layer role="dialog" aria-modal="true" aria-label={$t('imged_title')} tabindex="-1">
    {#if Screen}
      <Screen
        source={imageEditor.current}
        ondone={(r) => imageEditor.done(r)}
        oncancel={() => void imageEditor.cancel()}
        ondirty={(d) => imageEditor.setDirty(d)}
      />
    {:else}
      <div class="wait"><span class="spin"><Icon name="loader" size={28} /></span></div>
    {/if}
  </div>
{/if}

<style>
  .stage { position: fixed; inset: var(--overlay-inset, 0); border-radius: var(--overlay-radius, 0); overflow: hidden; z-index: var(--z-modal); background: rgba(6, 6, 10, 0.95); }
  .wait { position: absolute; inset: 0; display: flex; align-items: center; justify-content: center; color: #fff; }
</style>
