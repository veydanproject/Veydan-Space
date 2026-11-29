<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The first screen of the first start: the product by its name, and the two ways on — a new start, or the account the person has already (where the product has accounts). -->
<script lang="ts">
  import { locale, sloganOf, t, taglineOf } from '$lib/core/i18n';
  import { product } from '$lib/core/product';
  import BrandMark from '$lib/core/brand/BrandMark.svelte';
  import { brandModuleOfProduct } from '$lib/core/brand/marks';
  import { onboarding } from './store.svelte';

  let busy = $state(false);

  async function go(run: () => Promise<void>) {
    if (busy) return;
    busy = true;
    try {
      await run();
    } finally {
      busy = false;
    }
  }
</script>

<div class="ob-main center">
  <!-- The logo with its tagline (core/brand/marks.ts): the name is in it, the title stays for a screen reader. -->
  <span class="ob-logo ob-mark"><BrandMark module={brandModuleOfProduct(product.id)} kind="tagline" height={80} /></span>
  <h1 class="ob-title ob-hidden">{product.name}</h1>
  <!-- A slogan where the product has one; its tagline and what it keeps on the device otherwise. -->
  {#if sloganOf($locale)}
    <p class="ob-text">{sloganOf($locale)}</p>
  {:else}
    <p class="ob-text">{taglineOf($locale)}<br />{$t('ob_welcome_text')}</p>
  {/if}
</div>
<div class="ob-foot">
  <button type="button" class="btn btn-primary" disabled={busy} onclick={() => go(() => onboarding.next())}>{$t('ob_start')}</button>
  {#if onboarding.has('account')}
    <button type="button" class="btn btn-ghost" disabled={busy} onclick={() => go(() => onboarding.go('account', 'have'))}>{$t('ob_have_account')}</button>
  {/if}
</div>
