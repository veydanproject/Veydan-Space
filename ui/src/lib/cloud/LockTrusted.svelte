<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Забыл пароль» → «Слов нет? Через доверенных людей» on the locked screen
  of the owner's own device (cloud-recovery.md §8.5, «с запертого экрана»;
  `ModuleDef.lockRecover`). The key of the account is typed or pasted —
  the locked device never shows whose it is, it only refuses a key that is
  not its account —, then the same request as on a clean install
  (`RequestWaiting`), and at k confirmations a new PIN or password: the
  words put together open this lock in the backend and come back once, to
  be written down on step 3 of the flow. No restore, no copy read, nothing
  of the account changes. The request lives in the backend: this screen
  opens on it again after the app was away or the lock engaged.
-->
<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import type { LockRecoverProps } from '$lib/core/module';
  import LockSecretFields from '$lib/core/lock/LockSecretFields.svelte';
  import { lockSecretIssue } from '$lib/core/lock/secret';
  import type { LockKind } from '$lib/core/types';
  import Notice from '$lib/core/ui/Notice.svelte';
  import Actions from '$lib/cloud/Actions.svelte';
  import RequestWaiting from '$lib/cloud/RequestWaiting.svelte';
  import { RecoverStore, socialErrorKey } from '$lib/cloud/social.svelte';

  let { onback, onunlocked }: LockRecoverProps = $props();

  const store = new RecoverStore();
  let npub = $state('');
  let kind = $state<LockKind>('pin');
  let password = $state('');
  let confirm = $state('');
  let hint = $state('');
  let loaded = $state(false);
  let now = $state(Math.floor(Date.now() / 1000));
  let timer: ReturnType<typeof setInterval> | null = null;

  const view = $derived(store.view);
  const errorText = $derived.by(() => {
    const key = socialErrorKey(store.error);
    return key ? $t(key) : (store.error?.message ?? '');
  });
  const secretValid = $derived(lockSecretIssue(kind, password, confirm) === null);

  onMount(() => {
    // A request that runs on this device: the screen opens on it.
    void store.load(true).then(() => (loaded = true));
    let ticks = 0;
    timer = setInterval(() => {
      now = Math.floor(Date.now() / 1000);
      // The clock moves every second, the backend is asked every other one.
      if (++ticks % 2 === 0) void store.poll();
    }, 1000);
  });
  onDestroy(() => {
    if (timer) clearInterval(timer);
  });

  async function open() {
    const unlocked = await store.unlock({ password: password.trim(), kind, hint: hint.trim() || null });
    if (!unlocked) return;
    password = '';
    confirm = '';
    onunlocked(unlocked.words, unlocked.closed ? null : $t('cloud_recover_not_closed'));
  }
</script>

{#if !loaded}
  <p class="wait"><span class="spinner" aria-hidden="true"></span></p>
{:else if view.phase === 'collected'}
  <Notice tone="ok">{$t('cloud_lock_collected')}</Notice>
  <LockSecretFields bind:kind bind:password bind:confirm bind:hint disabled={store.busy} />
  {#if errorText}<Notice tone="danger">{errorText}</Notice>{/if}
  <Actions>
    <button class="btn btn-ghost" type="button" disabled={store.busy} onclick={() => store.cancel()}>{$t('cloud_recover_cancel')}</button>
    <button class="btn btn-primary" type="button" disabled={store.busy || !secretValid} onclick={open}>{$t('cloud_lock_open')}</button>
  </Actions>
{:else if view.phase === 'expired'}
  <p class="lead">{$t('cloud_recover_expired_title')}</p>
  <p class="sub">{$t('cloud_recover_expired')}</p>
  <Actions>
    <button class="btn btn-primary" type="button" onclick={() => store.cancel()}>{$t('cloud_link_again')}</button>
  </Actions>
{:else if view.phase === 'waiting'}
  <RequestWaiting {view} {now} error={errorText} oncancel={() => store.cancel()} />
{:else}
  <p class="lead">{$t('cloud_recover_title')}</p>
  <p class="sub">{$t('cloud_lock_intro')}</p>
  <form class="form" onsubmit={(e) => { e.preventDefault(); void store.start(npub, true); }}>
    <div class="form-group">
      <label for="cloud-lock-npub">{$t('cloud_recover_npub_label')}</label>
      <input id="cloud-lock-npub" class="mono" type="text" bind:value={npub} placeholder="npub1…" spellcheck="false" autocapitalize="off" autocomplete="off" disabled={store.busy} />
    </div>
    {#if view.phase === 'preparing'}
      <p class="wait"><span class="spinner" aria-hidden="true"></span>{$t('cloud_recover_preparing')}</p>
    {/if}
    {#if errorText}<div class="error-msg" role="alert">{errorText}</div>{/if}
    <Actions>
      <button class="btn btn-ghost" type="button" onclick={onback} disabled={store.busy}>{$t('cloud_lock_words')}</button>
      <button class="btn btn-primary" type="submit" disabled={store.busy || !npub.trim()}>{$t('cloud_recover_go')}</button>
    </Actions>
  </form>
{/if}

<style>
  .lead { margin: 0; font-size: var(--fs-base); font-weight: var(--fw-semibold); color: var(--text); }
  .sub { margin: 0; font-size: var(--fs-sm); color: var(--text-2); line-height: var(--lh-snug); }
  .form { display: flex; flex-direction: column; gap: var(--sp-3); }
  input { width: 100%; }
  input::placeholder { font-family: var(--font-ui); }
  .wait { margin: 0; display: flex; align-items: center; gap: var(--sp-2); color: var(--text-2); font-size: var(--fs-base); }
  .spinner { width: 14px; height: 14px; flex-shrink: 0; }
</style>
