<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Confirm this device», the three ways of internal/pq-plan.md row 24: from another device (the linking
  of the module Cloud, /cloud/link), with the backup line (`messenger_pq_take_backup`) or with the 12
  words (`cloud_recovery_take_secret`). Each refusal has its own sentence (pq/codes.ts). The device is
  confirmed when `messenger_pq_status` says it holds the secret; the screen goes by itself then.
  Linking goes over the servers of Veydan only: with the user's own servers that way is not offered and the
  key backup stands first (task 10 of the review of 2026-12-12). A fourth way for the person who has neither
  another device nor a copy: the key made anew (`messenger_pq_reset`, reason `lost`), after what it costs is
  said and ticked (task 4). A key kept here that does not read has its own block of the same reset.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { toast } from '$lib/core/ui/toast.svelte';
  import { messengerApi } from '../api';
  import { messengerStore } from '../store.svelte';
  import { pqFlowRefusal, pqResetRefusal } from './codes';
  import { pqStore } from './pqStore.svelte';
  import { confirmWays, type ConfirmWay } from './ways';

  type Way = ConfirmWay;
  let way = $state<Way | null>(null);
  let line = $state('');
  let password = $state('');
  let words = $state('');
  let busy = $state(false);
  let error = $state('');

  const tr = (key: string) => $t(key as 'msg_title');

  /** `installed`: the secret is in. Another answer is the word the record of the account refused it with. */
  async function settle(pq: string) {
    await pqStore.reload();
    if (pq !== 'installed') error = pqFlowRefusal(pq, tr);
    else if (pqStore.screen !== 'confirm') toast.success($t('msg_pq_confirmed'));
    // Taken, and the account has not confirmed the device yet: say what is true.
    else error = $t('msg_pq_installed_wait');
  }

  async function takeLine() {
    error = '';
    busy = true;
    try {
      const taken = await messengerApi.pq.takeBackup(line.trim(), password);
      password = '';
      await settle(taken.pq);
    } catch (e) {
      error = pqFlowRefusal(e, tr);
    } finally {
      busy = false;
    }
  }

  async function takeWords() {
    error = '';
    busy = true;
    try {
      const taken = await messengerApi.pq.takeWords(words.trim());
      await settle(taken.pq);
      if (taken.pq === 'installed') words = '';
    } catch (e) {
      error = pqFlowRefusal(e, tr);
    } finally {
      busy = false;
    }
  }

  /**
   * The key made anew, only after the person ticked that they know what it costs: the key kept here does not read
   * (its own block), or the person has neither another device nor a copy (the fourth way). Both are the reset with the
   * reason `lost`: nobody else holds the key (pqaccount.rs `PqResetReason::Lost`).
   */
  const unreadable = $derived(!!pqStore.status?.unreadable);
  /** What can work here: no link with the user's own servers (refused whatever the code, `no_host`), the key backup first then. */
  const ways = $derived(confirmWays({ ownServers: messengerStore.serversMode === 'own', cloud: pqStore.cloud, unreadable }));
  let resetting = $state(false);
  let sure = $state(false);

  async function reset() {
    if (!sure) return;
    error = '';
    resetting = true;
    try {
      await messengerApi.pq.reset();
      sure = false;
      await pqStore.reload();
    } catch (e) {
      error = pqResetRefusal(e, tr);
    } finally {
      resetting = false;
    }
  }

  const pick = (w: Way) => { way = way === w ? null : w; error = ''; sure = false; };
</script>

<div class="ways">
  {#if ways.includes('device')}
  <section class="way">
    <button class="head" aria-expanded={way === 'device'} onclick={() => pick('device')}>
      <span class="tile"><Icon name="smartphone" size={18} /></span>
      <span class="what"><b>{$t('msg_pq_way_device')}</b><small>{$t('msg_pq_way_device_sub')}</small></span>
      <Icon name={way === 'device' ? 'chevron-up' : 'chevron-down'} size={16} />
    </button>
    {#if way === 'device'}
      <div class="body">
        <p>{$t('msg_pq_way_device_text')}</p>
        <a class="btn btn-primary" href="/cloud/link">{$t('msg_pq_way_device_go')}</a>
      </div>
    {/if}
  </section>
  {/if}

  <section class="way">
    <button class="head" aria-expanded={way === 'line'} onclick={() => pick('line')}>
      <span class="tile"><Icon name="key" size={18} /></span>
      <span class="what"><b>{$t('msg_pq_way_line')}</b><small>{$t('msg_pq_way_line_sub')}</small></span>
      <Icon name={way === 'line' ? 'chevron-up' : 'chevron-down'} size={16} />
    </button>
    {#if way === 'line'}
      <div class="body">
        <label class="field"><span>{$t('msg_pq_line_label')}</span>
          <input type="text" bind:value={line} autocomplete="off" autocapitalize="off" spellcheck="false" disabled={busy} /></label>
        <label class="field"><span>{$t('msg_id_backup_password')}</span>
          <input type="password" bind:value={password} autocomplete="current-password" disabled={busy} /></label>
        <button class="btn btn-primary" disabled={busy || !line.trim() || !password} onclick={takeLine}>{$t('msg_pq_confirm_btn')}</button>
      </div>
    {/if}
  </section>

  {#if ways.includes('words')}
  <section class="way">
    <button class="head" aria-expanded={way === 'words'} onclick={() => pick('words')}>
      <span class="tile"><Icon name="file-text" size={18} /></span>
      <span class="what"><b>{$t('msg_pq_way_words')}</b><small>{$t('msg_pq_way_words_sub')}</small></span>
      <Icon name={way === 'words' ? 'chevron-up' : 'chevron-down'} size={16} />
    </button>
    {#if way === 'words'}
      <div class="body">
        <label class="field"><span>{$t('msg_pq_words_label')}</span>
          <textarea rows="3" bind:value={words} autocomplete="off" autocapitalize="off" spellcheck="false" disabled={busy}></textarea></label>
        <button class="btn btn-primary" disabled={busy || !words.trim()} onclick={takeWords}>{$t('msg_pq_confirm_btn')}</button>
      </div>
    {/if}
  </section>
  {/if}

  {#if ways.includes('anew')}
  <section class="way">
    <button class="head" aria-expanded={way === 'anew'} onclick={() => pick('anew')}>
      <span class="tile"><Icon name="refresh-cw" size={18} /></span>
      <span class="what"><b>{$t('msg_pq_way_anew')}</b><small>{$t('msg_pq_way_anew_sub')}</small></span>
      <Icon name={way === 'anew' ? 'chevron-up' : 'chevron-down'} size={16} />
    </button>
    {#if way === 'anew'}
      <div class="body">
        <p>{$t('msg_pq_anew_text')}</p>
        <!-- What is lost, before the tick: messages that wait here, the other devices, the copies, the contacts. -->
        <div class="warn" role="note"><Icon name="alert-triangle" size={16} /><span>{$t('msg_pq_anew_warn')}</span></div>
        <label class="check">
          <input type="checkbox" bind:checked={sure} disabled={resetting} />
          <span>{$t('msg_pq_reset_check')}</span>
        </label>
        <button class="btn btn-danger" disabled={!sure || resetting} onclick={reset}>{$t('msg_pq_reset_btn')}</button>
      </div>
    {/if}
  </section>
  {/if}

  {#if error}<div class="error-msg" role="alert">{error}</div>{/if}

  {#if unreadable}
    <section class="reset">
      <b>{$t('msg_pq_reset_title')}</b>
      <p>{$t('msg_pq_reset_text')}</p>
      <div class="warn" role="note"><Icon name="alert-triangle" size={16} /><span>{$t('msg_pq_reset_warn')}</span></div>
      <label class="check">
        <input type="checkbox" bind:checked={sure} disabled={resetting} />
        <span>{$t('msg_pq_reset_check')}</span>
      </label>
      <button class="btn btn-danger" disabled={!sure || resetting} onclick={reset}>{$t('msg_pq_reset_btn')}</button>
    </section>
  {/if}
</div>

<style>
  .ways { display: flex; flex-direction: column; gap: var(--sp-2); width: 100%; text-align: left; }
  .way { border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--surface-2); overflow: hidden; }
  .head {
    display: flex; align-items: center; gap: var(--sp-3); width: 100%; min-height: 56px; padding: var(--sp-2) var(--sp-3);
    background: none; border: none; color: var(--text); font: inherit; text-align: left; cursor: pointer;
  }
  .tile {
    flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center; width: 36px; height: 36px;
    border-radius: var(--radius-sm); background: var(--accent-bg); color: var(--accent-text);
  }
  .what { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .what b { font-size: var(--fs-base); font-weight: var(--fw-semibold); }
  .what small { font-size: var(--fs-sm); color: var(--text-2); }
  .body { display: flex; flex-direction: column; gap: var(--sp-3); padding: var(--sp-1) var(--sp-3) var(--sp-3); }
  .body p { margin: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .body .btn { align-self: flex-end; text-decoration: none; }
  .field { display: flex; flex-direction: column; gap: 6px; }
  .field span { color: var(--text-2); font-size: var(--fs-sm); font-weight: var(--fw-bold); }
  .field input, .field textarea {
    font: inherit; color: var(--text); background: var(--surface-3); border: 1px solid var(--border);
    border-radius: var(--radius); padding: 0 var(--sp-3);
  }
  .field input { min-height: 44px; }
  .field textarea { padding: var(--sp-2) var(--sp-3); resize: vertical; }
  .reset {
    display: flex; flex-direction: column; gap: var(--sp-3); padding: var(--sp-3);
    border: 1px solid var(--danger-border, var(--border)); border-radius: var(--radius-lg); background: var(--surface-2);
  }
  .reset p { margin: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .warn { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); color: var(--danger-text); }
  .check { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); cursor: pointer; }
  .check input { margin-top: 3px; }
  .reset .btn { align-self: flex-start; }
  .error-msg { display: flex; align-items: flex-start; gap: var(--sp-2); font-size: var(--fs-sm); color: var(--danger-text); }
</style>
