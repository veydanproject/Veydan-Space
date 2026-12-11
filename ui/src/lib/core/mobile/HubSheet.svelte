<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import Icon from '$lib/core/Icon.svelte';
  import AttentionDot from '$lib/core/ui/AttentionDot.svelte';
  import { t } from '$lib/core/mobile/i18n';
  import { registry } from '$lib/core/registry';
  import type { NavItem } from '$lib/core/module';
  import { product } from '$lib/core/product';
  import BrandMark from '$lib/core/brand/BrandMark.svelte';
  import { brandModuleOf } from '$lib/core/brand/marks';
  import BottomSheet from './BottomSheet.svelte';

  let { open, onclose }: { open: boolean; onclose: () => void } = $props();

  // Home, the modules' entries, then Settings; the current one is the entry
  // whose route the path starts with (Home only on `/`). A module with a bar
  // of its own (the notes) has no Home tab: this is its way back to Home.
  const apps = $derived<NavItem[]>([
    { id: 'home', title: 'nav_home', icon: 'home', href: '/' },
    ...registry.nav(),
    { id: 'settings', title: 'app_settings', icon: 'settings', href: '/settings', dot: () => registry.settingsAttention() },
  ]);
  let current = $derived(
    apps.find((a) => a.href && (a.href === '/' ? page.url.pathname === '/' : page.url.pathname === a.href || page.url.pathname.startsWith(a.href + '/')))?.id,
  );

  // Home is asked for by name: the default app, which `/` would open, is not
  // meant. The apps are roots of the bar: one replaces the other in the history.
  function pick(app: NavItem) {
    onclose();
    void goto(app.id === 'home' ? '/?home' : (app.href ?? '/'), { replaceState: true });
  }
</script>

<BottomSheet {open} {onclose}>
  <div class="head">
    <span class="mark"><BrandMark module={brandModuleOf(page.url.pathname)} height={40} /></span>
    <h2>{product.name}</h2>
    <p>{$t('hub_sub')}</p>
  </div>
  <div class="m-grid">
    {#each apps as app (app.id)}
      <button type="button" class="m-tile" class:active={current === app.id} onclick={() => pick(app)}>
        <AttentionDot on={app.dot?.() ?? false}><Icon name={app.icon} size={24} /></AttentionDot>
        <span class="label">{$t(app.title)}</span>
      </button>
    {/each}
  </div>
</BottomSheet>

<style>
  .head {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 2px;
    padding-bottom: var(--sp-2);
  }
  .head .mark { display: flex; height: 40px; margin-bottom: var(--sp-1); color: var(--text); }
  h2 { margin: 0; font-size: var(--fs-xl); font-weight: var(--fw-bold); letter-spacing: var(--ls-tight); line-height: var(--lh-tight); }
  p { margin: 0; color: var(--text-2); font-size: var(--fs-sm); }
  .m-grid { padding-bottom: var(--sp-2); }
</style>
