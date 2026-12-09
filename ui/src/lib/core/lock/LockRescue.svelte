<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The way out when the PIN does not open a key the vault replaced (platform-spec 8.1, «Отказ от того, что
  ждёт»): the PIN or password this device had before, or the recovery key, opens what waits; with neither,
  the person types DELETE and what only those keys read is deleted. Where the lock does not open the key of
  the vault and the vault has a recovery key, giving up asks for it first (`recovery_unused`). What goes with
  it, module by module (the key of the messenger, the keys of the channels, what the Cloud keeps here), is
  said by each module's note (`ModuleDef.vaultResetNote`, platform-spec 8): of every module of the product,
  on or off, whose boxes the lock says would lose values (`LockStatus.give_up_boxes`, `giveUpNotes`).
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { api } from '$lib/core/api';
  import { t, type TranslationKey } from '$lib/core/i18n';
  import { registry } from '$lib/core/registry';
  import { isMobile } from '$lib/core/platform';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { formatError } from '$lib/core/utils';
  import { asksRecoveryFirst, giveUpNotes, giveUpReady, GIVE_UP_WORD, rescueRefusal, rescueShown, rescueState } from '$lib/core/lock/rescue';

  let closed = $state(0);
  let loaded = $state(false);
  let secret = $state('');
  let step = $state<'open' | 'giveup'>('open');
  let typed = $state('');
  let lockSecret = $state('');
  let saidNoRecovery = $state(false);
  let busy = $state(false);
  let error = $state('');
  let info = $state('');

  const status = $derived(appLock.status);
  const phase = $derived(rescueState({ closed, status }));
  const shown = $derived(loaded && (rescueShown({ closed, status }) || info !== ''));
  const asksRecovery = $derived(asksRecoveryFirst(status));
  const ready = $derived(giveUpReady({ typed, lockOn: status.enabled, secret: lockSecret, saidNoRecovery, asksRecovery }));
  // What goes with what is closed: the sentences of the modules whose boxes lose values, as their state has it now.
  const losses = $derived(giveUpNotes(registry, status.give_up_boxes));

  async function read() {
    try {
      closed = await api.lock.replacedKeys();
    } catch {
      closed = 0;
    }
    loaded = true;
  }
  onMount(() => void read());

  async function run(task: () => Promise<void>) {
    busy = true;
    error = '';
    info = '';
    try {
      await task();
    } catch (e) {
      const refusal = rescueRefusal(e);
      error = refusal.key ? $t(refusal.key) : formatError(e);
      if (refusal.then === 'recovery') {
        saidNoRecovery = false;
        step = 'open';
      }
      if (refusal.then === 'refresh') {
        await appLock.refresh();
        await read();
      }
    } finally {
      busy = false;
    }
  }

  const open = () =>
    run(async () => {
      closed = await api.lock.replacedKeysOpen(secret.trim());
      secret = '';
      await appLock.refresh();
      info = closed === 0 ? $t('lock_rescue_opened') : $t('lock_rescue_left', { n: String(closed) });
    });

  const giveUp = () =>
    run(async () => {
      appLock.status = await api.lock.giveUp(typed.trim(), status.enabled ? lockSecret : null, saidNoRecovery);
      typed = '';
      lockSecret = '';
      step = 'open';
      await read();
      info = $t('lock_giveup_done');
    });
</script>

{#if shown}
  <div class="card rescue" class:mobile={isMobile}>
    <div class="head">
      <Icon name="alert-triangle" size={18} />
      <h3>{$t('lock_rescue_title')}</h3>
      {#if closed > 0}<span class="count">{$t('lock_rescue_count', { n: String(closed) })}</span>{/if}
    </div>

    {#if phase === 'update'}
      <Notice tone="warn">{$t('lock_rescue_unsupported')}</Notice>
    {:else if phase === 'done'}
      {#if info}<Notice tone="ok">{info}</Notice>{/if}
    {:else if step === 'open'}
      <p class="text">{$t('lock_rescue_text')}</p>
      <label class="field">
        <span>{$t('lock_rescue_field')}</span>
        <input type="password" bind:value={secret} autocomplete="off" autocapitalize="off" spellcheck="false" disabled={busy} />
      </label>
      {#if error}<div class="fail" role="alert">{error}</div>{/if}
      {#if info}<Notice tone="ok">{info}</Notice>{/if}
      <div class="foot">
        <button class="btn btn-ghost" type="button" disabled={busy} onclick={() => { step = 'giveup'; error = ''; info = ''; }}>{$t('lock_rescue_none')}</button>
        <button class="btn btn-primary" type="button" disabled={busy || !secret.trim()} onclick={open}>{$t('lock_rescue_open')}</button>
      </div>
    {:else}
      <p class="text strong">{$t('lock_giveup_text')}</p>
      {#each losses as key (key)}<p class="text">{$t(key as TranslationKey)}</p>{/each}
      {#if asksRecovery}
        <Notice tone="warn">{$t('lock_giveup_recovery')}</Notice>
        <label class="check">
          <input type="checkbox" bind:checked={saidNoRecovery} disabled={busy} />
          <span>{$t('lock_giveup_no_recovery')}</span>
        </label>
      {/if}
      {#if status.enabled}
        <label class="field">
          <span>{$t('settings_lock_current')}</span>
          <input type="password" bind:value={lockSecret} autocomplete="off" disabled={busy} />
        </label>
      {/if}
      <label class="field">
        <span>{$t('lock_giveup_type', { word: GIVE_UP_WORD })}</span>
        <input type="text" bind:value={typed} autocomplete="off" autocapitalize="off" spellcheck="false" disabled={busy} />
      </label>
      {#if error}<div class="fail" role="alert">{error}</div>{/if}
      <div class="foot">
        <button class="btn btn-ghost" type="button" disabled={busy} onclick={() => { step = 'open'; error = ''; }}>{$t('common_back')}</button>
        <button class="btn btn-danger" type="button" disabled={busy || !ready} onclick={giveUp}>{$t('lock_giveup_go')}</button>
      </div>
    {/if}
  </div>
{/if}

<style>
  .rescue { padding: var(--sp-4); display: flex; flex-direction: column; gap: var(--sp-3); }
  .head { display: flex; align-items: center; gap: var(--sp-2); color: var(--warn-text); }
  .head h3 { margin: 0; flex: 1; min-width: 0; font-size: var(--fs-md); font-weight: var(--fw-semibold); color: var(--text); }
  .count { font-size: var(--fs-xs); color: var(--text-3); white-space: nowrap; }
  .text { margin: 0; font-size: var(--fs-sm); line-height: var(--lh-base); color: var(--text-2); }
  .text.strong { color: var(--text); }
  .field { display: flex; flex-direction: column; gap: 4px; font-size: var(--fs-xs); color: var(--text-3); }
  .field input {
    width: 100%; min-height: var(--control-h-lg); padding: 0 var(--sp-3); font: inherit; font-size: var(--fs-sm);
    border: 1px solid var(--border); border-radius: var(--radius-field); background-color: var(--surface-3); color: var(--text-body);
  }
  .check { display: flex; align-items: flex-start; gap: var(--sp-3); font-size: var(--fs-base); line-height: var(--lh-snug); cursor: pointer; color: var(--text-body); }
  .check input { margin-top: 1px; }
  .fail { padding: var(--sp-3); border-radius: var(--radius-md); background: var(--danger-bg); color: var(--text); font-size: var(--fs-sm); overflow-wrap: anywhere; }
  .foot { display: flex; justify-content: flex-end; flex-wrap: wrap; gap: var(--sp-2); padding-top: var(--sp-3); border-top: 1px solid var(--divider); }
  .mobile .foot { flex-direction: column-reverse; align-items: stretch; }
  .mobile .foot .btn { width: 100%; min-height: var(--control-h-lg); justify-content: center; }
</style>
