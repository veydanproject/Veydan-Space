<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import type { Snippet } from 'svelte';
  import { isMobile } from '$lib/core/platform';
  import { api, type StartError } from '$lib/core/api';
  import { registry } from '$lib/core/registry';
  import { loadLocaleFiles, locale } from '$lib/core/i18n';
  import { get } from 'svelte/store';
  import { product } from '$lib/core/product';
  import { answerWithin, isMobileOs, retryOnce, START_TIMEOUT_MS, started as startWorked, wrongPlatform } from '$lib/core/start';
  import { updateRequired } from '$lib/core/store/update-required.svelte';
  import { chromeBridge } from '$lib/core/ui/chrome';
  import { firstScreenSettled } from '$lib/core/ui/firstScreen';

  let { children }: { children: Snippet } = $props();

  const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

  // The window, the task switcher and the screen reader name the product.
  if (typeof document !== 'undefined') document.title = product.name;

  /**
   * The screen shown instead of the shell. On a computer it stands inside the
   * window's frame, so the window can still be moved and closed. `hostOs` is
   * known when the UI of the other platform was loaded: the frame follows the
   * device, not the UI.
   */
  async function errorView(error: StartError | null, hostOs?: string) {
    const desktop = hostOs ? !isMobileOs(hostOs) : !isMobile;
    const [{ default: Screen }, Frame] = await Promise.all([
      import('$lib/core/StartErrorScreen.svelte'),
      desktop ? import('$lib/core/desktop/WindowFrame.svelte').then((m) => m.default) : null,
      loadLocaleFiles(get(locale)),
    ]);
    return { error, Screen, Frame, hostOs: hostOs ?? null };
  }

  // The backend is asked once, before anything is mounted: in a degraded start
  // no other command works, so only the error screen is fetched. Otherwise the
  // shell of the build's platform is fetched — `virtual:veydan-modules/shell`:
  // the other platform's shell is not in the build at all, so neither its CSS
  // nor its preload can reach this UI (ui/vite-veydan-modules.js) —, and the
  // registry of the product's modules is loaded before the shell and the
  // pages read it.
  async function start() {
    const error = await api.app.startError().catch((e) => {
      console.error('app_start_error failed', e);
      return null;
    });
    if (error) return errorView(error);
    // The phone UI in a desktop window (or the reverse) is a build that took
    // the other platform's pages: say so instead of mounting the wrong shell.
    if (isTauri) {
      const host = await api.system.hostInfo().catch(() => null);
      if (wrongPlatform(isMobile, host?.os)) {
        console.error(`the UI was built for ${isMobile ? 'a phone' : 'a computer'}, the app runs on ${host?.os}`);
        return errorView(null, host?.os);
      }
    }
    // The language's files too: the shell opens in its language, not in English first.
    // What the network asks of this build too (heard first, then asked): a block
    // known now shows its screen, not the shell first.
    const [{ default: Shell }] = await Promise.all([
      import('virtual:veydan-modules/shell'),
      registry.load(),
      loadLocaleFiles(get(locale)),
      updateRequired.start(),
    ]);
    return { Shell };
  }

  /**
   * The screen of an update the network asks for with `block`, in place of the
   * shell (store/update-required): on a computer inside the window's frame.
   */
  async function blockView() {
    const [{ default: Screen }, Frame] = await Promise.all([
      import('$lib/core/UpdateRequiredScreen.svelte'),
      isMobile ? null : import('$lib/core/desktop/WindowFrame.svelte').then((m) => m.default),
    ]);
    return { Screen, Frame };
  }
  const blocked = $derived(updateRequired.blocked ? blockView() : null);

  // Once the app is on the screen, the shell holds a block for a safe moment:
  // a call, an editor, anything half typed stays (store/update-required). The
  // shell hears what the page shows — the modules that talk to the network
  // stop with the screen of the update — and what each window is in the
  // middle of.
  let shellReady = $state(false);
  $effect(() => {
    if (!shellReady) return;
    if (updateRequired.blocked) updateRequired.markScreen();
    else updateRequired.markShown();
  });
  $effect(() => {
    if (shellReady) updateRequired.watch();
  });

  // A start that is not answered in time, or fails, reloads the page once;
  // a second failure shows a screen with a retry instead of a blank page.
  async function startOrSayWhy() {
    try {
      const view = await answerWithin(start(), START_TIMEOUT_MS);
      startWorked();
      return view;
    } catch (e) {
      console.error('the start of the page failed', e);
      if (retryOnce()) return new Promise<never>(() => {});
      return errorView(null);
    }
  }

  const started = startOrSayWhy();
  void started.then((view) => {
    shellReady = 'Shell' in view;
    // The phone's window shows the splash until this screen is drawn (the shell, the
    // screen of an error or of an update): after the `{#await}` has put it in place and
    // the modules have what it shows (the list of chats), at most a second more.
    setTimeout(() => void firstScreenSettled().then(() => chromeBridge()?.pageShown?.()), 0);
  });
</script>

{#await started then view}
  {#if 'Shell' in view && blocked}
    {#await blocked then block}
      {#if block.Frame}
        <block.Frame title={product.name}>
          <block.Screen framed />
        </block.Frame>
      {:else}
        <block.Screen />
      {/if}
    {/await}
  {:else if 'Shell' in view}
    <view.Shell>{@render children()}</view.Shell>
  {:else if view.Frame}
    <view.Frame title={product.name}>
      <view.Screen error={view.error} hostOs={view.hostOs} framed />
    </view.Frame>
  {:else}
    <view.Screen error={view.error} hostOs={view.hostOs} />
  {/if}
{/await}
