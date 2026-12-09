<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Hides the whole UI behind the PIN/password while the lock is engaged. A
  request of another module's way of «Забыл пароль» (the trusted people)
  that runs on this device opens again whenever the locked screen shows:
  the lock engaging, the app coming back from the background, «Забыл
  пароль» pressed after the person left the request by the arrow.
-->
<script lang="ts">
  import { onMount, untrack, type Snippet } from 'svelte';
  import { appLock } from '$lib/core/lock/store.svelte';
  import Icon from '$lib/core/Icon.svelte';
  import { t } from '$lib/core/i18n';
  import { lockInputAttrs } from '$lib/core/lock/secret';
  import { unlockErrorText } from '$lib/core/utils';
  import LockRecoverFlow from '$lib/core/lock/LockRecoverFlow.svelte';
  import { gateScreen, offersOtherWay, reopensOtherWay } from '$lib/core/lock/gate';
  import { confirmState } from '$lib/core/ui/confirm.svelte';
  import { registry } from '$lib/core/registry';

  interface Props {
    children: Snippet;
  }

  let { children }: Props = $props();

  let password = $state('');
  let error = $state(false);
  /** What the lock answered the last secret with: wrong, or the wait after wrong ones (`lock_wait`), which is not «wrong». */
  let errorText = $state('');
  let busy = $state(false);
  let input = $state<HTMLInputElement | null>(null);

  const kind = $derived(appLock.status.kind);
  const attrs = $derived(lockInputAttrs(kind));
  const hint = $derived(appLock.status.hint);
  // The recovery flow stays up after it unlocked the app: its last step shows the new key.
  const screen = $derived(
    gateScreen({
      ready: appLock.ready,
      failed: appLock.failed,
      locked: appLock.locked,
      recovering: appLock.recovering,
      keyPending: appLock.newRecoveryKey !== null,
    }),
  );

  /** Another module's way of «Забыл пароль», where one is on and the lock's second wrap is the 12 words. */
  const way = $derived(registry.lockRecover());
  const offered = $derived(
    offersOtherWay({ hasWay: !!way, hasRecovery: appLock.status.has_recovery, version: appLock.status.recovery_version }),
  );

  /** A request of that way runs on this device: the locked screen shows it again. */
  async function resume() {
    const w = way;
    if (!w || !offered) return;
    const running = await w.running().catch(() => false);
    if (reopensOtherWay({ locked: appLock.locked, recovering: appLock.recovering, offered, running })) {
      appLock.recoverOther = true;
      appLock.recovering = true;
    }
  }

  /**
   * «Забыл пароль»: a request of the other way that runs opens straight
   * away (the person left it by the arrow), else the 12 words.
   */
  async function forgot() {
    await resume();
    appLock.recovering = true;
  }

  onMount(() => {
    void appLock.refresh();
    void appLock.listen();
    const onVisible = () => {
      if (document.visibilityState === 'visible') void resume();
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => document.removeEventListener('visibilitychange', onVisible);
  });

  // The lock engaging closes the flow (a key it issued stays in the store and
  // step 3 comes back after the unlock) and opens again a request of another
  // way that runs: the request itself lives on in the backend. A read of the
  // status that finds the lock closed again is not the lock engaging.
  let wasLocked = false;
  $effect(() => {
    const locked = appLock.locked;
    if (locked === wasLocked) return;
    wasLocked = locked;
    if (!locked) return;
    password = '';
    error = false;
    untrack(() => {
      appLock.recovering = false;
      appLock.recoverOther = false;
      void resume();
    });
    queueMicrotask(() => input?.focus());
  });

  // A question asked before the lock engaged is answered "no" and its dialog
  // goes: nothing of the app is asked over the lock screen.
  $effect(() => {
    if (appLock.gated) confirmState.answer(false);
  });

  async function submit() {
    if (!password || busy) return;
    busy = true;
    try {
      await appLock.unlock(password);
      error = false;
      // The secret came back to mind: a request of another way has nothing left to open.
      void way?.forget().catch(() => {});
    } catch (e) {
      error = true;
      errorText = unlockErrorText(e);
      password = '';
      input?.focus();
    } finally {
      busy = false;
    }
  }
</script>

{#if screen === 'blank'}
  <div class="lock-screen"></div>
{:else if screen === 'error'}
  <div class="lock-screen">
    <div class="lock-card" role="alert">
      <span class="lock-tile"><Icon name="alert-triangle" size={24} /></span>
      <h3>{$t('lock_status_failed')}</h3>
      <button class="btn btn-primary" type="button" onclick={() => void appLock.refresh()}>{$t('common_try_again')}</button>
    </div>
  </div>
{:else if screen === 'recover'}
  <div class="lock-screen">
    <div class="lock-card wide">
      <LockRecoverFlow
        onback={() => {
          appLock.recovering = false;
          appLock.recoverOther = false;
        }}
        ondone={() => appLock.finishRecovery()}
      />
    </div>
  </div>
{:else if screen === 'lock'}
  <div class="lock-screen">
    <form class="lock-card" onsubmit={(e) => { e.preventDefault(); void submit(); }}>
      <span class="lock-tile"><Icon name="lock" size={24} /></span>
      <h3>{kind === 'pin' ? $t('lock_title_pin') : $t('lock_title_password')}</h3>
      <input
        bind:this={input}
        class:pin={kind === 'pin'}
        class:invalid={error}
        aria-invalid={!!error}
        type={kind === 'pin' ? 'text' : 'password'}
        inputmode={attrs.inputmode}
        pattern={attrs.pattern}
        bind:value={password}
        placeholder={kind === 'pin' ? $t('lock_kind_pin') : $t('lock_kind_password')}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
      />
      {#if error}
        <span class="error-msg">{errorText || $t('lock_wrong')}</span>
        {#if hint}<span class="hint">{$t('lock_hint_prefix', { hint })}</span>{/if}
      {/if}
      <button class="btn btn-primary" type="submit" disabled={!password || busy}>{$t('lock_unlock')}</button>
      <button class="forgot" type="button" onclick={() => void forgot()}>{$t('lock_forgot')}</button>
    </form>
  </div>
{:else}
  {@render children()}
{/if}

<style>
  .lock-screen {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    height: 100%;
    min-height: 0;
    padding: var(--sp-4);
    padding-top: max(var(--sp-4), var(--sat, 0px));
    overflow-y: auto;
    background: var(--bg-image), var(--bg);
  }
  .lock-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--sp-4);
    width: 400px;
    max-width: 100%;
    padding: var(--sp-8);
    border: 1px solid var(--border);
    border-radius: var(--radius-card);
    background: var(--surface);
    box-shadow: var(--shadow-lg);
    color: var(--text-2);
  }
  .lock-tile {
    display: inline-flex; align-items: center; justify-content: center;
    width: 56px; height: 56px; border-radius: var(--radius-lg);
    background: var(--accent-bg); color: var(--accent-text);
  }
  .lock-card.wide { width: 440px; align-items: stretch; }
  .lock-card h3 { margin: 0; font-size: var(--fs-xl); font-weight: var(--fw-bold); color: var(--text); text-align: center; }
  .lock-card input {
    width: 100%;
    min-height: 40px;
    padding: 0 10px;
    font: inherit;
    text-align: center;
    border: 1px solid var(--control-border);
    border-radius: var(--radius);
    background: var(--surface-3);
    color: var(--text);
  }
  .lock-card input.invalid { border-color: var(--danger); }
  .lock-card input.pin { -webkit-text-security: disc; }
  .lock-card .btn { width: 100%; justify-content: center; }
  .hint { text-align: center; }
  .forgot {
    border: none;
    background: transparent;
    color: var(--accent-text);
    font: inherit;
    font-size: var(--fs-sm);
    font-weight: var(--fw-bold);
    cursor: pointer;
  }
  .forgot:hover { text-decoration: underline; }
</style>
