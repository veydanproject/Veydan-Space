<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import '@fontsource-variable/manrope/index.css';
  import '@fontsource-variable/jetbrains-mono/index.css';
  import '$lib/core/fonts/cjk.css';
  import '$lib/core/styles/tokens.css';
  import '$lib/core/styles/base.css';
  import { page } from '$app/stores';
  import { goto } from '$app/navigation';
  import { onMount, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import type { Snippet } from 'svelte';
  import { t, locale, isLocale, localeChosen, type TranslationKey } from '$lib/core/i18n';
  import type { TrayLabels } from '$lib/core/api';
  import type { ToolItem } from '$lib/core/module';
  import { theme, toggleTheme } from '$lib/core/theme';
  import Icon from '$lib/core/Icon.svelte';
  import AttentionDot from '$lib/core/ui/AttentionDot.svelte';
  import { api, isSecondaryWindow, windowLabel } from '$lib/core/api';
  import CommandPalette from '$lib/core/desktop/CommandPalette.svelte';
  import { commands, registerDirectoryCommands } from '$lib/core/commands';
  import { leavesOff, registry } from '$lib/core/registry';
  import SetupCard from '$lib/core/onboarding/SetupCard.svelte';
  import Wizard from '$lib/core/onboarding/Wizard.svelte';
  import { onboarding } from '$lib/core/onboarding/store.svelte';
  import ConfirmHost from '$lib/core/ui/ConfirmHost.svelte';
  import ImageEditorHost from '$lib/core/ui/image-editor/ImageEditorHost.svelte';
  import ToastHost from '$lib/core/ui/ToastHost.svelte';
  import { installTooltips } from '$lib/core/ui/tooltip';
  import { installFocusMode } from '$lib/core/focusMode';
  import { installScrolling } from '$lib/core/scrolling';
  import { appLock } from '$lib/core/lock/store.svelte';
  import AppLockGate from '$lib/core/lock/AppLockGate.svelte';
  import LinkInbox from '$lib/core/links/LinkInbox.svelte';
  import { updaterStore } from '$lib/core/store/updater.svelte';
  import UpdateBanner from '$lib/core/desktop/UpdateBanner.svelte';
  import UpdateRequiredBanner from '$lib/core/UpdateRequiredBanner.svelte';
  import { listen } from '@tauri-apps/api/event';
  import { syncStore } from '$lib/core/store/sync.svelte';
  import UIInspector from '$lib/core/inspector/UIInspector.svelte';
  import { inspectorApp } from '$lib/core/inspector/inspector.svelte';
  import { matches, stockHistoryChord } from '$lib/core/keybindings';
  import { product } from '$lib/core/product';
  import WindowFrame from '$lib/core/desktop/WindowFrame.svelte';
  import BrandMark from '$lib/core/brand/BrandMark.svelte';
  import { brandModuleOf, brandWidest } from '$lib/core/brand/marks';
  import { isCsd } from '$lib/core/desktop/csd';
  import { registerShellCommands } from '$lib/core/desktop/shell-commands';

  let { children }: { children: Snippet } = $props();

  // What the product's modules put into the shell (platform-spec 11.7): the
  // navigation, the top bar's buttons, the overlays. The registry is loaded
  // by the root layout before the shell mounts; a module the user switches
  // off leaves them at once (section 12).
  const nav = $derived(registry.nav());
  const tools = $derived(registry.tools());
  const titleTools = $derived(tools.filter((tool) => tool.place === 'title'));
  const barTools = $derived(tools.filter((tool) => tool.place !== 'title'));
  const bottomOverlays = $derived(registry.overlays('bottom'));
  const contentOverlays = $derived(registry.overlays('content'));
  const windowOverlays = $derived(registry.overlays('window'));

  const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
  // A module's own window (the notes popout, quick capture): theme and chrome only.
  const standaloneNotes = isSecondaryWindow();
  const windowTitle = standaloneNotes ? registry.windowTitle(windowLabel()) : undefined;

  // A product of one module with one screen (Notes, Pass, Chat) has nothing
  // to navigate between: no navigation row and no second bar with the name
  // the title bar already shows. With client-side decorations (Linux) the
  // title bar carries the tools, the theme toggle and Settings; on Windows
  // and macOS, whose title bar is the system's, one slim bar does.
  const only = registry.only;
  const single = $derived(only !== undefined && nav.length <= 1);
  /** The screen is outside the module (Settings): the chrome shows the way back. */
  const away = $derived(single && $page.url.pathname.startsWith('/settings'));
  const homeTitle = $derived(only ? $t(only.title as TranslationKey) : '');

  // The mark of the brand (core/brand/marks.ts): the matte symbol of the
  // module the user is in (Space: Chat in the messenger, Notes in the
  // notes...; every other product its own). Space's bar shows the symbol
  // alone, larger (the owner, 2026-11-29); the slim bar of one module keeps
  // the product's name beside it.
  const brandModule = $derived(brandModuleOf($page.url.pathname));
  const brandH = $derived(single ? 30 : 36);
  // Every symbol is the same size (marks.ts), so the navigation beside it
  // does not move when the user goes to another module.
  const brandW = $derived(Math.ceil(brandH * brandWidest('symbol')));

  /** Settings is a place to return from: its button closes it when it is open. */
  function toggleSettings() {
    void goto(isActive('/settings') ? '/' : '/settings');
  }

  // Build the tray menu strings for the active locale: the shell's own and the
  // modules' entries. Parametrized entries ({n}) are passed as raw templates —
  // the backend fills in the count.
  function buildTrayLabels(): TrayLabels {
    const tt = get(t);
    return {
      show: tt('tray_show'),
      hide: tt('tray_hide'),
      quit: tt('tray_quit'),
      tooltip: tt('tray_tooltip'),
      ...registry.trayLabels(),
    };
  }

  /**
   * Fresh webview profile (new install or app rename): take the language saved
   * in the database, chosen here before or on another computer (it syncs). A
   * language this version does not have, and no language at all, leave the
   * guess from the system. The database is written by the language picker
   * alone (Settings): a start that wrote its own language would undo the
   * choice another computer synced.
   */
  async function restoreLocale() {
    if (!isTauri || localeChosen()) return;
    try {
      const saved = await api.settings.getLocale();
      if (isLocale(saved) && saved !== get(locale)) locale.set(saved);
    } catch {}
  }

  // The tray menu follows the app language.
  function syncTrayLabels() {
    if (!isTauri) return;
    api.settings.setTrayLabels(buildTrayLabels()).catch(() => {});
  }

  /** Plain text fields use the browser undo stack; the rich editor handles its own. */
  function isNativeTextField(target: EventTarget | null): boolean {
    if (target instanceof HTMLTextAreaElement) return !target.readOnly && !target.disabled;
    if (!(target instanceof HTMLInputElement) || target.readOnly || target.disabled) return false;
    const skip = ['button', 'checkbox', 'radio', 'file', 'range', 'color', 'submit', 'reset', 'image', 'hidden'];
    return !skip.includes(target.type);
  }

  function handleKeyBack(e: KeyboardEvent) {
    if (!e.defaultPrevented && isNativeTextField(e.target)) {
      if (matches(e, 'edit.undo')) {
        e.preventDefault();
        document.execCommand('undo');
        return;
      }
      if (matches(e, 'edit.redo')) {
        e.preventDefault();
        document.execCommand('redo');
        return;
      }
      if (stockHistoryChord(e)) {
        e.preventDefault();
        return;
      }
    }
    if (matches(e, 'app.inspector')) {
      e.preventDefault();
      inspectorApp.toggle();
      return;
    }
    if (e.altKey && e.key === 'ArrowLeft') {
      e.preventDefault();
      window.history.back();
    }
  }

  function handleMouseBack(e: MouseEvent) {
    if (e.button === 3) {
      e.preventDefault();
      window.history.back();
    }
  }

  // The page of a module the user switched off: the shell goes to `/`.
  $effect(() => {
    if (!standaloneNotes && leavesOff($page.url.pathname)) void goto('/', { replaceState: true });
  });

  onMount(() => {
    registerShellCommands();
    registerDirectoryCommands();
    // Every module's commands: the palette lists those of the modules that are on.
    for (const m of registry.modules) {
      commands.as(m.id, () => {
        m.commands?.();
        if (m.palette) commands.addProvider(m.palette);
      });
    }
    const unsub = theme.subscribe((val) => {
      document.body.dataset.theme = val;
    });
    const uninstallTooltips = installTooltips();
    const uninstallFocusMode = installFocusMode();
    const uninstallScrolling = installScrolling();

    // Notes popout: only theme + window chrome. Main window owns tray / dock / updater,
    // and starts the modules (their stores, subscriptions and tray entries).
    if (!standaloneNotes) {
      void appLock.listen();
      void registry.startAll();
    }

    // Native back button support for WebKitGTK (Tauri on Linux)
    window.addEventListener('keydown', handleKeyBack);
    window.addEventListener('mouseup', handleMouseBack);

    const unlistenSyncData = standaloneNotes ? Promise.resolve(() => {}) : syncStore.listenDataChanged();

    const unsubLocale = standaloneNotes
      ? () => {}
      : // `t`, not `locale`: it changes once the files of a new language are here.
        t.subscribe(() => syncTrayLabels());
    if (!standaloneNotes) void restoreLocale().then(syncTrayLabels);

    // The tray's own entries; a module's entries (profiles, the generator) are listened for by the module.
    // `listen` needs the Tauri bridge: the plain browser (`vite dev`) has none.
    const trayUnlisteners = standaloneNotes || !isTauri ? [] : [listen<string>('tray://navigate', (e) => goto(e.payload))];

    let updateTimer: ReturnType<typeof setTimeout> | undefined;
    if (!standaloneNotes) {
      updaterStore.init();
      updateTimer = setTimeout(() => updaterStore.check(true), 5000);
    }

    return () => {
      uninstallTooltips();
      uninstallFocusMode();
      uninstallScrolling();
      unsub();
      if (updateTimer) clearTimeout(updateTimer);
      window.removeEventListener('keydown', handleKeyBack);
      window.removeEventListener('mouseup', handleMouseBack);
      unlistenSyncData.then((fn) => fn());
      unsubLocale();
      trayUnlisteners.forEach((p) => p.then((fn) => fn()));
      if (!standaloneNotes) registry.stopAll();
    };
  });

  // The top bar holds every module's entries: when they do not fit the window,
  // the bar tightens its spacing, then shows the entries as icons with the name
  // as a tooltip, then drops the product's name by the logo. A window narrower
  // still (440 px) scrolls the bar sideways instead of squeezing its icons
  // into each other (ROO-481). The width each step needs is worked out from the entries'
  // text rather than read back from the bar after a change: a webview may
  // restyle later than the read, and the step would then be measured wrong.
  // The numbers mirror the styles of .topbar-inner and .nav-link below.
  const NAV_FIT = [
    { gap: 24, pad: 14, labels: true, name: true },
    { gap: 12, pad: 8, labels: true, name: true },
    { gap: 12, pad: 10, labels: false, name: true },
    { gap: 12, pad: 10, labels: false, name: false },
  ] as const;
  const NAV_ICON = 14;
  const NAV_INNER_GAP = 8;
  let topbarInner = $state<HTMLElement | null>(null);
  let navFit = $state(0);
  /** Even the last step is wider than the bar: the bar scrolls. */
  let navScrolls = $state(false);
  let measure: CanvasRenderingContext2D | null = null;
  function textWidth(el: Element | null): number {
    if (!el) return 0;
    const cs = getComputedStyle(el);
    measure ??= document.createElement('canvas').getContext('2d');
    if (!measure) return (el as HTMLElement).offsetWidth;
    measure.font = `${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
    return measure.measureText(el.textContent ?? '').width;
  }
  function fitNav() {
    const el = topbarInner;
    if (!el) return;
    const navEl = el.querySelector<HTMLElement>('.topbar-nav');
    const links = [...el.querySelectorAll<HTMLElement>('.nav-link')];
    const labels = links.map((a) => textWidth(a.querySelector('.nav-label')));
    const badges = links.map((a) => a.querySelector<HTMLElement>('.nav-badge')?.offsetWidth ?? 0);
    const navGap = navEl ? parseFloat(getComputedStyle(navEl).columnGap) || 0 : 0;
    const brand = el.querySelector<HTMLElement>('.topbar-brand');
    const logo = brandW;
    // Space's bar has the symbol alone: no name to give up.
    const name = brand && single ? (parseFloat(getComputedStyle(brand).columnGap) || 0) + textWidth(brand.querySelector('.brand-name')) : 0;
    // Without the tail a scrolled bar gives its buttons (.topbar-right.scrolls).
    const right = el.querySelector<HTMLElement>('.topbar-right');
    const fixed =
      logo +
      (right ? right.offsetWidth - (parseFloat(getComputedStyle(right).paddingRight) || 0) : 0) +
      navGap * Math.max(0, links.length - 1);
    const width = (step: (typeof NAV_FIT)[number]) =>
      fixed +
      (step.name ? name : 0) +
      2 * step.gap +
      links.reduce(
        (sum, _, i) =>
          sum + 2 * step.pad + NAV_ICON + (step.labels ? NAV_INNER_GAP + labels[i] : 0) + (badges[i] ? NAV_INNER_GAP + badges[i] : 0),
        0,
      );
    let level = 0;
    while (level < NAV_FIT.length - 1 && width(NAV_FIT[level]) > el.clientWidth) level++;
    navFit = level;
    navScrolls = width(NAV_FIT[level]) > el.clientWidth;
  }
  $effect(() => {
    const el = topbarInner;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => fitNav());
    observer.observe(el);
    el.addEventListener('wheel', wheelBar, { passive: false });
    // The bar is first laid out with the fallback font; the real one is narrower.
    document.fonts?.addEventListener('loadingdone', fitNav);
    void document.fonts?.ready.then(fitNav);
    return () => {
      observer.disconnect();
      el.removeEventListener('wheel', wheelBar);
      document.fonts?.removeEventListener('loadingdone', fitNav);
    };
  });
  // Other entries or other words: measure again once they are on the bar.
  $effect(() => {
    void nav.map((item) => item.id).join();
    void $locale;
    untrack(fitNav);
  });
  /** A scrolled bar: the wheel of a mouse moves it sideways. */
  function wheelBar(e: WheelEvent) {
    if (!navScrolls || !topbarInner || Math.abs(e.deltaX) >= Math.abs(e.deltaY)) return;
    topbarInner.scrollLeft += e.deltaY;
    e.preventDefault();
  }
  // A scrolled bar: the open module stays in sight.
  $effect(() => {
    void $page.url.pathname;
    if (navScrolls) untrack(() => topbarInner?.querySelector('.nav-link.active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' }));
  });

  function isActive(href: string) {
    if (href === '/') return $page.url.pathname === '/';
    return $page.url.pathname.startsWith(href);
  }

  // Settings and the cloud's card of the lock are one place: the icon is lit on both.
  const settingsActive = $derived(isActive('/settings') || isActive('/cloud'));
  // A module asks the settings to say something at their top (`ModuleDef.settingsNotice`): a dot on their gear.
  const settingsDot = $derived(registry.settingsAttention());

  // Settings are two panes 12 from the window's sides, like a module's columns.
  const fullWidth = $derived(standaloneNotes || registry.fullWidth($page.url.pathname) || $page.url.pathname === '/settings');
</script>

{#snippet toolButton(tool: ToolItem)}
  <button
    class="titlebar-btn"
    onclick={tool.onclick}
    aria-label={$t(tool.title as TranslationKey)}
    title={$t(tool.title as TranslationKey)}
  >
    <Icon name={tool.icon} size={15} />
  </button>
{/snippet}

{#snippet themeIcon()}
  {#if $theme === 'dark'}
    <Icon name="sun" size={15} />
  {:else}
    <Icon name="moon" size={15} />
  {/if}
{/snippet}

<!-- Back from Settings to the product's one module. -->
{#snippet backHome(cls: string)}
  <a href="/" class={cls} title={$t('nav_back_to', { name: homeTitle })}>
    <Icon name="chevron-left" size={15} />
    <span>{homeTitle}</span>
  </a>
{/snippet}

{#snippet titleLead()}
  {#if away && !appLock.gated}
    {@render backHome('titlebar-btn titlebar-back')}
  {/if}
{/snippet}

<!-- The title bar's buttons (client-side decorations): nothing of the app is reachable behind the lock gate (locked, or the recovery flow before its Done). -->
{#snippet titleButtons()}
  {#if !standaloneNotes}
    {@const gated = appLock.gated}
    {@const quick = single && !gated ? barTools.length : 0}
    {@const last = (single ? 1 : 0) + (gated ? 0 : 1)}
    {#if !gated}
      {#each titleTools as tool (tool.id)}{@render toolButton(tool)}{/each}
      {#if single}
        {#if titleTools.length && quick}{@render toolsSep()}{/if}
        {#each barTools as tool (tool.id)}{@render toolButton(tool)}{/each}
      {/if}
    {/if}
    {#if (!gated && titleTools.length || quick) && last}{@render toolsSep()}{/if}
    {#if single}
      <button class="titlebar-btn" onclick={toggleTheme} aria-label={$t('theme_toggle')} title={$t('theme_toggle')}>
        {@render themeIcon()}
      </button>
    {/if}
    {#if !gated}
      <button
        class="titlebar-btn"
        class:active={settingsActive}
        onclick={single ? toggleSettings : () => goto('/settings')}
        aria-label={$t('nav_settings')}
        aria-pressed={single ? isActive('/settings') : undefined}
        title={$t('nav_settings')}
      >
        <AttentionDot on={settingsDot}><Icon name="settings" size={15} /></AttentionDot>
      </button>
    {/if}
  {/if}
{/snippet}

<!-- A hairline between two groups of the bar's buttons: the notes | the pass tools | theme and Settings. -->
{#snippet toolsSep()}
  <span class="tools-sep" aria-hidden="true"></span>
{/snippet}

<WindowFrame
  title={windowTitle ? $t(windowTitle as TranslationKey) : product.name}
  lead={titleLead}
  tools={titleButtons}
>
  <AppLockGate>
  {#if !standaloneNotes && !(single && isCsd)}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <header class="topbar" class:slim={single} class:csd={isCsd}>
     <div class="topbar-inner" class:fit-tight={navFit >= 1} class:scrolls={navScrolls} bind:this={topbarInner}>
      <a href="/" class="topbar-brand" aria-label={product.name}>
        <span class="brand-mark-tile" style:width="{brandW}px"><BrandMark module={brandModule} height={brandH} /></span>
        {#if single}
          <span class="brand-name" class:hidden={navFit >= 3}>{product.name}</span>
        {/if}
      </a>

      {#if single}
        <!-- One module, one screen: no navigation row; only the way back from Settings. -->
        <nav class="topbar-nav">
          {#if away}{@render backHome('nav-link')}{/if}
        </nav>
      {:else}
      <nav class="topbar-nav" class:scrolls={navScrolls}>
        {#each nav as item (item.id)}
          {@const badge = item.badge?.() ?? 0}
          <a
            href={item.href}
            class="nav-link"
            class:active={isActive(item.href ?? '/')}
            class:tight={navFit === 1}
            class:icon-only={navFit >= 2}
            title={navFit >= 2 ? $t(item.title as TranslationKey) : undefined}
            aria-label={navFit >= 2 ? $t(item.title as TranslationKey) : undefined}
          >
            <Icon name={item.icon} size={16} />
            <span class="nav-label" class:hidden={navFit >= 2}>{$t(item.title as TranslationKey)}</span>
            {#if badge > 0}<span class="count-pill nav-badge">{badge > 99 ? '99+' : badge}</span>{/if}
          </a>
        {/each}
      </nav>
      {/if}

      <div class="topbar-right" class:scrolls={navScrolls}>
        {#if !isCsd}
          {#each titleTools as tool (tool.id)}
            <button class="theme-toggle" onclick={tool.onclick} title={$t(tool.title as TranslationKey)}>
              <Icon name={tool.icon} size={15} />
            </button>
          {/each}
        {/if}
        {#if !isCsd && titleTools.length && barTools.length}{@render toolsSep()}{/if}
        {#each barTools as tool (tool.id)}
          <button class="theme-toggle" onclick={tool.onclick} title={$t(tool.title as TranslationKey)}>
            <Icon name={tool.icon} size={15} />
          </button>
        {/each}
        {#if ((!isCsd && titleTools.length) || barTools.length)}{@render toolsSep()}{/if}
        <button class="theme-toggle" onclick={toggleTheme} title={$t('theme_toggle')}>
          {@render themeIcon()}
        </button>
        {#if single}
          <!-- Named, so it is not taken for a module's own settings gear. -->
          <button class="theme-toggle labelled" class:active={settingsActive} onclick={toggleSettings} aria-pressed={isActive('/settings')}>
            <AttentionDot on={settingsDot}><Icon name="settings" size={15} /></AttentionDot>
            <span>{$t('nav_settings')}</span>
          </button>
        {:else if !isCsd}
          <button class="theme-toggle" class:active={settingsActive} onclick={() => goto('/settings')} title={$t('nav_settings')}>
            <AttentionDot on={settingsDot}><Icon name="settings" size={15} /></AttentionDot>
          </button>
        {/if}
      </div>
     </div>
    </header>
  {/if}
  {#if !standaloneNotes}
    <UpdateBanner />
  {/if}

  <div class="content-wrap">
    <main class="content" class:content--full={fullWidth} class:content--page={!fullWidth}>
      {@render children()}
    </main>
    {#if !standaloneNotes}
      <!-- Over the page, inside the frame: the terminal drawers of the ssh module. -->
      {#each contentOverlays as overlay (overlay.key)}
        <overlay.component />
      {/each}
    {/if}
  </div>

  {#if !standaloneNotes}
    <!-- The bottom bars, in flow: the SSH sessions, the dock of running profiles. -->
    {#each bottomOverlays as overlay (overlay.key)}
      <overlay.component />
    {/each}
    <CommandPalette />
  {/if}
  </AppLockGate>
</WindowFrame>

{#if !standaloneNotes && !appLock.gated}
  <!-- Outside the frame: the modules' drawers and banners. -->
  {#each windowOverlays as overlay (overlay.key)}
    <overlay.component firstStart={onboarding.active} />
  {/each}
  <!-- A link clicked outside the app, read once it is unlocked. -->
  <LinkInbox />
  <!-- A new data file: the first start (section 12), and what it left to set up. -->
  <Wizard />
  <SetupCard floating />
  <!-- The network asks for an update (a block is the root layout's screen). -->
  <UpdateRequiredBanner />
{/if}
<!-- The app's confirmation questions (ui/confirm.svelte.ts), above everything else. -->
{#if !appLock.gated}
  <!-- The picture editor any module may open (ui/image-editor/editor.svelte.ts); a confirmation comes over it. -->
  <ImageEditorHost />
  <ConfirmHost />
{/if}
<ToastHost />
<UIInspector />

<style>
  /* Design tokens live in $lib/styles/tokens.css; global reset + primitives
     (.btn, .icon-btn, .form-*, .page, .card, .badge, .tab, .empty-state,
     .spinner, …) live in $lib/styles/base.css. Both imported at top of script. */

  /* The window's frame and title bar are WindowFrame.svelte's. */

  /* The way back from Settings, after the name in the title bar. */
  :global(.titlebar-btn.titlebar-back) {
    margin-left: var(--sp-2);
    padding: 0 10px 0 6px;
    text-decoration: none;
    color: var(--text-2);
  }

  /* ── Top Bar ── a floating glass plate: 12 from the sides of the window
     like the panes below it, 4 under the window's own title bar; the glass of the conversation's head
     (60 % of --glass-bar, the strong edge, the owner, 2026-11-27), solid --bg-2 without a blur. */
  .topbar {
    height: var(--topbar-h);
    margin: var(--sp-3) var(--sp-3) 0;
    padding: 0 var(--sp-3) 0 var(--sp-4);
    border-radius: var(--radius-head);
    background: color-mix(in srgb, var(--glass-bar) 60%, transparent);
    -webkit-backdrop-filter: var(--pane-filter);
    backdrop-filter: var(--pane-filter);
    border: 1px solid var(--pane-strong-border);
    box-shadow: var(--pane-highlight), var(--pane-shadow);
    display: flex;
    align-items: center;
    flex-shrink: 0;
    z-index: 10;
  }
  @media (prefers-reduced-transparency: reduce) { .topbar { background: var(--bg-2); } }
  @supports not ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px))) { .topbar { background: var(--bg-2); } }
  .topbar.csd { margin-top: var(--sp-1); }

  /* One module: the bar holds the name and the tools only. */
  .topbar.slim { height: 52px; }
  .topbar.slim .brand-name { font-size: var(--fs-base); }
  .topbar.slim .nav-link,
  .topbar.slim .theme-toggle { height: 34px; }
  .topbar.slim .theme-toggle { width: 34px; }

  .topbar-inner {
    display: flex;
    align-items: center;
    gap: var(--sp-5);
    width: 100%;
    min-width: 0;
  }

  .topbar-brand {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    text-decoration: none;
    color: var(--text);
    flex-shrink: 0;
  }

  .brand-mark-tile {
    display: flex;
    align-items: center;
    flex-shrink: 0;
    color: var(--text);
  }

  .brand-name {
    font-weight: var(--fw-extrabold);
    font-size: var(--fs-md);
    white-space: nowrap;
  }

  .topbar-nav {
    display: flex;
    align-items: center;
    gap: 2px;
    flex: 1;
    min-width: 0;
  }

  /* The count of a module is the .count-pill of base.css. */
  .nav-link {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    height: var(--control-h);
    padding: 0 var(--sp-3);
    border-radius: var(--radius-lg);
    text-decoration: none;
    color: var(--text-2);
    font-size: var(--fs-base);
    font-weight: var(--fw-semibold);
    white-space: nowrap;
    flex-shrink: 0;
    transition: background var(--dur-fast), color var(--dur-fast);
  }

  .nav-link:hover { background: var(--surface-hover); color: var(--text); }
  .nav-link.active { background: var(--accent-bg); color: var(--accent-text); box-shadow: inset 0 0 0 1px var(--accent-border); }

  /* The steps of fitNav(): tighter spacing, then icons only. Each element
     carries its own class: WebKitGTK does not restyle descendants when only
     an ancestor's class changes under a scoped (`:where`) selector. */
  .topbar-inner.fit-tight { gap: 0.75rem; }
  .nav-link.tight { padding: 0 8px; }
  .nav-link.icon-only { gap: 4px; padding: 0 10px; }
  .nav-label.hidden,
  .brand-name.hidden { display: none; }
  /* The last step: the icons keep their size and the bar scrolls, faded at
     the edge; the tail past the last button keeps it out of the fade. */
  .topbar-inner.scrolls {
    overflow-x: auto;
    scrollbar-width: none;
    -webkit-mask-image: linear-gradient(to right, #000 calc(100% - 24px), transparent);
    mask-image: linear-gradient(to right, #000 calc(100% - 24px), transparent);
  }
  .topbar-inner.scrolls::-webkit-scrollbar { display: none; }
  .topbar-nav.scrolls { flex: none; }
  .topbar-right.scrolls { padding-right: 24px; }

  .topbar-right {
    display: flex;
    align-items: center;
    gap: var(--sp-1);
    margin-left: auto;
    flex-shrink: 0;
  }

  /* The quick buttons: 36, flat until hovered, an 18px glyph. */
  .theme-toggle {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 36px;
    height: 36px;
    padding: 0;
    background: transparent;
    border: 1px solid transparent;
    border-radius: var(--radius-md);
    color: var(--text-soft);
    cursor: pointer;
    transition: background var(--dur-fast), border-color var(--dur-fast), color var(--dur-fast);
  }
  .tools-sep { flex: none; width: 1px; height: 20px; align-self: center; background: var(--border); margin: 0 var(--sp-1); }
  .theme-toggle > :global(.icon) { width: 18px; height: 18px; }
  .theme-toggle.labelled {
    width: auto;
    gap: 6px;
    padding: 0 10px;
    font-size: var(--fs-sm);
    font-weight: var(--fw-semibold);
  }
  .topbar.slim .theme-toggle.labelled { width: auto; }
  .theme-toggle.active { background: var(--accent-bg); border-color: var(--accent-border); color: var(--accent-text); }
  .theme-toggle:hover:not(:disabled) { background: var(--surface-hover); border-color: var(--border-2); color: var(--text); }

  /* ── Content ── */
  .content {
    flex: 1;
    overflow-y: auto;
    scrollbar-gutter: stable;
    padding: var(--sp-6) var(--rail-pad-x);
    background: transparent;
    min-height: 0;
  }
  .content--full {
    padding: var(--sp-3);
    scrollbar-gutter: auto;
  }
  /* A page with no columns is one island: the panes' radius, 12 from the frame. */
  .content--page {
    margin: var(--sp-3);
    border-radius: var(--radius-pane);
    background: var(--pane-island, var(--pane));
  }

  /* The page and, over it, the modules' content overlays (the terminal drawers end where the bottom bars begin). */
  .content-wrap {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
</style>
