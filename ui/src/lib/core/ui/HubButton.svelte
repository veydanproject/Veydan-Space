<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The product's logo in a screen header: opens the sheet of the apps. Absent in a product of one module. -->
<script lang="ts">
  import { page } from '$app/state';
  import { hub } from '$lib/core/mobile/hub.svelte';
  import { product } from '$lib/core/product';
  import BrandMark from '$lib/core/brand/BrandMark.svelte';
  import { brandModuleOf } from '$lib/core/brand/marks';
</script>

{#if hub.available}
  <button type="button" class="hub" onclick={() => hub.open()} aria-label={product.name}>
    <BrandMark module={brandModuleOf(page.url.pathname)} height={30} />
  </button>
{/if}

<style>
  .hub {
    display: inline-flex; align-items: center; justify-content: center; flex-shrink: 0;
    width: 44px; height: 44px; padding: 0; border: none; border-radius: 50%; background: none; cursor: pointer;
    color: var(--text);
  }
  .hub:active { background: var(--surface-3); }
</style>
