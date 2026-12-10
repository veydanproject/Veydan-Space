<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Восстановить аккаунт» → «Через доверенных людей» (cloud-recovery.md
  §8.5, §11): the key of the account, «готовим запрос…», then «Запрос
  отправлен» with the code to say by voice, the timer of 30 minutes,
  «Подтвердили: 1 из 3 — npub1…abc», «Поделиться ссылкой», «Отменить»
  (`RequestWaiting`, shared with the way of the locked screen);
  at k confirmations the copy is read (nothing written) and, for an account
  with a lock, its PIN or password is asked — remembered or new — then the
  restore of §7; then the 12 words once more.
-->
<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import { t } from '$lib/core/i18n';
  import { appLock } from '$lib/core/lock/store.svelte';
  import RecoveryKeyCard from '$lib/core/lock/RecoveryKeyCard.svelte';
  import { IDLE_REQUEST, NO_SECRET, OFFLINE_CODES, VAULT_UNREACHABLE } from '$lib/cloud/api';
  import RestoreSecret from '$lib/cloud/RestoreSecret.svelte';
  import { emptySecretState, restoreSecretOf } from '$lib/cloud/restoreSecret';
  import Actions from '$lib/cloud/Actions.svelte';
  import RequestWaiting from '$lib/cloud/RequestWaiting.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import StateView from '$lib/cloud/StateView.svelte';
  import { RecoverStore, socialErrorKey } from '$lib/cloud/social.svelte';
  import { sentenceKey, vaultWordOf } from '$lib/cloud/vaultWords';

  const store = new RecoverStore();
  let npub = $state('');
  let secret = $state(emptySecretState());
  let wordsDone = $state(false);
  let now = $state(Math.floor(Date.now() / 1000));
  let timer: ReturnType<typeof setInterval> | null = null;

  const view = $derived(store.view);
  /** The storage of the account is out of reach: the restore without it is offered. */
  const vaultAway = $derived(store.error?.code === VAULT_UNREACHABLE);
  // Plain words: never the developer's text or the addresses of servers (QA 2026-12-10, F5).
  const errorText = $derived.by(() => {
    if (vaultAway) return $t('cloud_vault_unreachable');
    // Veydan Cloud not reached on the way: nothing is gone, the same step goes again.
    if (store.error && OFFLINE_CODES.includes(store.error.code)) return $t('cloud_err_no_host');
    if (store.error?.code === 'wrong_password') return $t('cloud_restore_wrong_old');
    if (store.error?.code === 'lock_secret_needed') return $t('cloud_restore_lock_needed');
    const key = socialErrorKey(store.error);
    if (key) return $t(key);
    // Any other refusal in words: a word of the vault or of the account has its sentence, the rest the general one.
    return store.error ? $t(sentenceKey(vaultWordOf(store.error) ?? store.error.code)) : '';
  });
  const typed = $derived(restoreSecretOf(secret));
  /** The key is together: whether the account has a lock (`null` while the copy is read). */
  let needsSecret = $state<boolean | null>(null);
  const ready = $derived(needsSecret === false || (needsSecret === true && typed !== null));
  let peeking = false;
  /** `view.tried` when the copy was read last: another key is read again. */
  let peekedFor = -1;
  $effect(() => {
    if (view.phase !== 'collected') {
      // Back to waiting: the next key together is read anew.
      needsSecret = null;
      return;
    }
    if (peeking || (needsSecret !== null && peekedFor === view.tried)) return;
    peeking = true;
    needsSecret = null;
    void store.look().then(({ lock, tried }) => {
      peeking = false;
      // The key the answer is of: another one dropped later is read anew.
      peekedFor = tried;
      // A copy that could not be read: the secret is asked, as the safe way.
      needsSecret = lock ?? true;
    });
  });

  onMount(() => {
    // A request already under way on this device: the screen opens on it;
    // one for the lock belongs to the locked screen.
    void store.load(false).then(() => {
      if (store.view.for_lock) store.view = IDLE_REQUEST;
    });
    let ticks = 0;
    timer = setInterval(() => {
      now = Math.floor(Date.now() / 1000);
      // The clock moves every second, the server is asked every other one.
      if (++ticks % 2 === 0) void store.poll();
    }, 1000);
  });
  onDestroy(() => {
    if (timer) clearInterval(timer);
  });

  async function finish(withoutVault = false) {
    const given = needsSecret ? typed : NO_SECRET;
    if (!given) return;
    if (await store.finish(given, withoutVault)) {
      secret = emptySecretState();
      await appLock.refresh();
    } else if (store.error?.code === 'lock_secret_needed') {
      needsSecret = true;
    }
  }
</script>

{#if store.recovered}
  {#if wordsDone}
    <StateView tone="ok" title={$t('cloud_restore_done')}>
      {#if store.recovered.restored.vault_absent}<p>{$t('cloud_w_vault_absent')}</p>
      {:else if !store.recovered.restored.vault_joined}<p>{$t('cloud_link_done_vault')}</p>{/if}
      {#if !store.recovered.closed}<p>{$t('cloud_recover_not_closed')}</p>{/if}
      {#snippet actions()}
        <Actions><button class="btn btn-primary" type="button" onclick={() => goto('/messenger')}>{$t('common_open')}</button></Actions>
      {/snippet}
    </StateView>
  {:else}
    <Notice tone="ok">{$t('cloud_recover_done')}</Notice>
    <RecoveryKeyCard code={store.recovered.words} ondone={() => (wordsDone = true)} />
  {/if}
{:else if view.phase === 'collected'}
  <Notice tone="ok">{$t('cloud_recover_collected')}</Notice>
  {#if needsSecret === null}
    <p class="wait"><span class="spinner" aria-hidden="true"></span>{$t('cloud_restore_phase_reading')}</p>
  {:else if needsSecret}
    <RestoreSecret bind:state={secret} disabled={store.busy} />
  {/if}
  {#if errorText}<Notice tone="danger">{errorText}</Notice>{/if}
  <Actions>
    {#if vaultAway}
      <button class="btn btn-ghost" type="button" disabled={store.busy || !ready} onclick={() => finish(true)}>{$t('cloud_vault_skip')}</button>
    {/if}
    <button class="btn btn-primary" type="button" disabled={store.busy || !ready} onclick={() => finish()}>{$t('common_restore')}</button>
  </Actions>
{:else if view.phase === 'expired'}
  <StateView tone="info" title={$t('cloud_recover_expired_title')}>
    <p>{$t('cloud_recover_expired')}</p>
    {#snippet actions()}
      <Actions><button class="btn btn-primary" type="button" onclick={() => store.cancel()}>{$t('cloud_link_again')}</button></Actions>
    {/snippet}
  </StateView>
{:else if view.phase === 'waiting'}
  <RequestWaiting {view} {now} error={errorText} oncancel={() => store.cancel()} />
{:else}
  <p class="text">{$t('cloud_recover_intro')}</p>
  <form class="form" onsubmit={(e) => { e.preventDefault(); void store.start(npub); }}>
    <div class="form-group">
      <label for="cloud-recover-npub">{$t('cloud_recover_npub_label')}</label>
      <input id="cloud-recover-npub" class="mono" type="text" bind:value={npub} placeholder="npub1…" spellcheck="false" autocapitalize="off" autocomplete="off" disabled={store.busy} />
    </div>
    {#if view.phase === 'preparing'}
      <p class="wait"><span class="spinner" aria-hidden="true"></span>{$t('cloud_recover_preparing')}</p>
    {/if}
    {#if errorText}<div class="error-msg" role="alert">{errorText}</div>{/if}
    <Actions>
      <a class="btn btn-ghost" href="/messenger">{$t('common_back')}</a>
      <button class="btn btn-primary" type="submit" disabled={store.busy || !npub.trim()}>{$t('cloud_recover_go')}</button>
    </Actions>
  </form>
{/if}

<style>
  .text { margin: 0; color: var(--text-2); font-size: var(--fs-base); line-height: var(--lh-base); }
  .form { display: flex; flex-direction: column; gap: var(--sp-3); }
  input::placeholder { font-family: var(--font-ui); }
  .wait { margin: 0; display: flex; align-items: center; gap: var(--sp-2); color: var(--text-2); font-size: var(--fs-base); }
  .spinner { width: 14px; height: 14px; flex-shrink: 0; }
</style>
