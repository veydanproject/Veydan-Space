<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Shown instead of the shell while the network asks this build to be updated
  with `block` (internal/platform-spec.md 14.8, store/update-required): the
  button of the update, «Check again» (the shell asks the network now: a
  block lifted by the project lets the app in; a failed ask says so),
  the save of the data where the product has one, else the line that the
  data stays on the device (UpdateRequiredExport), and, on a computer, the
  one that closes the window. The screen stands in place of the whole
  shell, its lock screen too: a save asks for the lock first, which shows
  here in place of the card until it is opened or the person turns back.
  Nothing else of the app is reachable, the modules that talk to the network
  stand still, and nothing of its data is touched: the updated app opens it
  as it was. On a computer the root layout puts the screen inside the
  window's frame (`framed`).
-->
<script lang="ts">
  import '@fontsource-variable/manrope/index.css';
  import '@fontsource-variable/jetbrains-mono/index.css';
  import '$lib/core/fonts/cjk.css';
  import '$lib/core/styles/tokens.css';
  import '$lib/core/styles/base.css';
  import { onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import { isDesktop } from '$lib/core/platform';
  import { syncAndroidChrome, theme } from '$lib/core/theme';
  import Icon from '$lib/core/Icon.svelte';
  import UpdateRequiredExport from '$lib/core/UpdateRequiredExport.svelte';
  import AppLockGate from '$lib/core/lock/AppLockGate.svelte';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { startUpdate, updateRequired } from '$lib/core/store/update-required.svelte';
  import { updaterStore } from '$lib/core/store/updater.svelte';

  let { framed = false }: { framed?: boolean } = $props();

  let busy = $state(false);
  const version = $derived(updateRequired.answer?.below ?? '');
  /** A computer updates by its updater when it can; otherwise the shell must know a place. */
  const canUpdate = $derived(updateRequired.answer?.can_open || (isDesktop && updaterStore.supported));
  const failed = $derived(!!updateRequired.error || updaterStore.status === 'error');

  // Subscribing applies data-theme to <body>: the shell that does it is not mounted.
  $effect(() => {
    void $theme;
  });

  onMount(() => {
    syncAndroidChrome($theme);
    if (isDesktop) void updaterStore.init();
  });

  async function update() {
    if (busy) return;
    busy = true;
    try {
      await startUpdate(isDesktop);
    } finally {
      busy = false;
    }
  }

  /** The save waits for the lock: resolved true once it is open, false when the person turns back. */
  let unlocking = $state<((open: boolean) => void) | null>(null);

  async function unlockFirst(): Promise<boolean> {
    await appLock.refresh();
    if (appLock.ready && !appLock.failed && !appLock.gated) return true;
    return new Promise((resolve) => {
      unlocking = resolve;
    });
  }

  $effect(() => {
    const done = unlocking;
    if (done && appLock.ready && !appLock.failed && !appLock.gated) {
      unlocking = null;
      done(true);
    }
  });

  function turnBack() {
    const done = unlocking;
    unlocking = null;
    done?.(false);
  }

  /** Window API of the webview, not a backend command. */
  async function closeWindow() {
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    await getCurrentWindow().close();
  }
</script>

<main class="update-required" class:framed class:unlocking={!!unlocking}>
  {#if unlocking}
    <div class="unlock">
      <button class="btn btn-ghost btn-sm back" onclick={turnBack}>
        <Icon name="arrow-left" size={16} />{$t('common_back')}
      </button>
      <AppLockGate>{#snippet children()}{/snippet}</AppLockGate>
    </div>
  {/if}
  <section class="card panel" class:gone={!!unlocking} role="alert">
    <div class="head">
      <span class="mark"><Icon name="circle-arrow-up" size={22} /></span>
      <h1>{$t('update_required_title')}</h1>
    </div>
    <p class="cause">{$t('update_required_text', { version })}</p>
    {#if updateRequired.checking}
      <p class="note" role="status">{$t('settings_update_checking')}</p>
    {:else if updaterStore.status === 'downloading'}
      <p class="note" role="status">{$t('settings_update_downloading')} {updaterStore.progress}%</p>
    {:else if updaterStore.status === 'installing'}
      <p class="note" role="status">{$t('settings_update_installing')}</p>
    {:else if failed}
      <p class="note">{$t('settings_update_failed')}</p>
    {/if}
    <UpdateRequiredExport {unlockFirst} />
    <div class="actions">
      {#if isDesktop}
        <button class="btn btn-ghost btn-sm" onclick={closeWindow}>{$t('common_close')}</button>
      {/if}
      <button class="btn btn-ghost btn-sm" disabled={updateRequired.checking} onclick={() => updateRequired.check()}>
        {$t('update_required_check')}
      </button>
      {#if canUpdate}
        <button class="btn btn-primary btn-sm" disabled={busy} onclick={update}>
          <Icon name="circle-arrow-up" size={16} />{$t('update_required_button')}
        </button>
      {/if}
    </div>
  </section>
</main>

<style>
  /* The same card as the screen of a failed start (StartErrorScreen). */
  .update-required {
    position: fixed;
    inset: 0;
    display: flex;
    overflow-y: auto;
    padding: var(--sp-6) var(--sp-4);
    padding-top: max(var(--sp-6), var(--sat, env(safe-area-inset-top, 0px)));
    padding-bottom: max(var(--sp-6), var(--sab, env(safe-area-inset-bottom, 0px)));
    background: var(--bg-image), var(--bg);
    color: var(--text);
  }
  /* Under the title bar of the window's frame. */
  .update-required.framed {
    position: static;
    flex: 1;
    min-height: 0;
  }

  /* The lock screen in place of the card, the card kept (its save waits). */
  .update-required.unlocking {
    padding: 0;
  }
  .unlock {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .unlock .back {
    align-self: flex-start;
    margin: var(--sp-3);
  }
  .panel.gone {
    display: none;
  }

  /* Auto margins centre the card and still let a tall one scroll from its top. */
  .panel {
    width: min(560px, 100%);
    margin: auto;
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .head {
    display: flex;
    align-items: center;
    gap: var(--sp-3);
  }

  .mark {
    flex-shrink: 0;
    width: 44px;
    height: 44px;
    border-radius: var(--radius-md);
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--accent-tint);
    color: var(--accent-text);
  }

  h1 {
    font-size: var(--fs-lg);
    font-weight: var(--fw-bold);
    line-height: var(--lh-tight);
    margin: 0;
  }

  .cause {
    margin: 0;
    color: var(--text-body);
    line-height: var(--lh-snug);
  }

  .note {
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--text-2);
    line-height: var(--lh-snug);
  }

  .actions {
    display: flex;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
</style>
