<!--
SPDX-FileCopyrightText: 2026 Veydan Project
SPDX-License-Identifier: AGPL-3.0-only
Additional terms of the licence (its section 7): NOTICE.md
-->
<script lang="ts">
  // One mark of the brand (marks.ts), in both themes: the one of the current
  // theme (<html data-theme>) shows, so a switch of the theme needs no script.
  // A symbol or a logo is inline; a tagline logo is an image. A mark drawn
  // alike in both themes is put in once.
  import { brandAspect, brandMarkup, brandTaglineUrl, brandThemed, type BrandKind, type BrandModule } from './marks';

  let { module, kind = 'symbol', height = 32 }: { module: BrandModule; kind?: BrandKind; height?: number } = $props();

  const light = $derived(kind === 'tagline' ? '' : brandMarkup(module, kind, 'light', height));
  const themed = $derived(kind === 'tagline' || brandThemed(module, kind));
  const dark = $derived(kind === 'tagline' || !themed ? '' : brandMarkup(module, kind, 'dark', height));
  const width = $derived(Math.round(height * brandAspect(module, kind) * 100) / 100);
</script>

{#if kind === 'tagline'}
  <span class="brand-mark">
    <img class="bm-light" src={brandTaglineUrl(module, 'light')} alt="" width={width} height={height} />
    <img class="bm-dark" src={brandTaglineUrl(module, 'dark')} alt="" width={width} height={height} />
  </span>
{:else if !themed}
  <span class="brand-mark">{@html light}</span>
{:else}
  <span class="brand-mark"><span class="bm-light">{@html light}</span><span class="bm-dark">{@html dark}</span></span>
{/if}

<style>
  .brand-mark {
    display: inline-flex;
    align-items: center;
    line-height: 0;
  }
  .brand-mark :global(svg) {
    display: block;
    max-width: 100%;
    height: auto;
  }
  /* Which of the two images shows is the rules below: no display here. */
  .brand-mark img {
    max-width: 100%;
    height: auto;
  }
  span.bm-light {
    display: contents;
  }
  img.bm-light {
    display: block;
  }
  .bm-dark {
    display: none;
  }
  :global(html[data-theme='dark']) .bm-light {
    display: none;
  }
  :global(html[data-theme='dark']) span.bm-dark {
    display: contents;
  }
  :global(html[data-theme='dark']) img.bm-dark {
    display: block;
  }
</style>
