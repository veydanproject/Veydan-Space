<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Шифрование» of a person (internal/pq-plan.md 7а), in the panel of a chat and in the card of a contact: the way
  the messages go and why; their protection key as this device took it — when, when the network last confirmed it,
  its fingerprint, its changes; the safety code of the pair and whether it was checked. Without a key of the person
  there is nothing to compare: no code. Without one and without a word of the relays it is «not known yet»; on a device
  to be confirmed it says so, and that the code is checked after it (the owner's words of 2026-12-12).
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { messengerStore } from '../store.svelte';
  import { pqStore } from './pqStore.svelte';
  import { date } from '../shared/time';
  import { changeRows, codeState, fingerprint, lostWay, wayWords } from './safety';
  import SafetyCode from './SafetyCode.svelte';

  interface Props {
    peer: string;
    name: string;
  }
  let { peer, name }: Props = $props();

  // From the store: an event that changes the person's key, the way or the check reads it again (pqStore.svelte.ts).
  // A chat with myself has no pair to compare: nothing is asked or drawn.
  const view = $derived(peer === messengerStore.identity?.pubkey ? null : pqStore.peerView(peer));
  let codeOpen = $state(false);
  let changesOpen = $state(false);

  const hybrid = $derived(view?.way === 'hybrid');
  const unconfirmed = $derived(view?.way === 'unconfirmed');
  const words = $derived(wayWords(view?.way));
  const check = $derived(view ? codeState(view) : 'unverified');
  /** A check that no longer stands, on a device that shows no code now: said here too (№9 of the review, point 3). */
  const lostNoCode = $derived(lostWay(view));
</script>

{#if view}
  <section class="box card sec">
    <span class="label">{$t('msg_pq_sec_title')}</span>

    <div class="way" class:on={hybrid}>
      <Icon name={hybrid ? 'shield-check' : unconfirmed || view.way === 'unknown' ? 'shield-question' : 'shield-off'} size={20} />
      <div class="way-text">
        <span class="way-title">{$t(words.title as 'msg_pq_sec_hybrid')}</span>
        <span class="hint">{$t(words.hint as 'msg_pq_sec_hybrid_sub')}</span>
        {#if unconfirmed}
          <span class="hint">{$t('msg_pq_sec_unconfirmed_code')}</span>
          <!-- DS-STUB: a button under the line of the way (the block has its button in the row of the code alone); it leads to the confirming of this device. -->
          <button class="btn btn-sm btn-primary confirm" type="button" onclick={() => pqStore.reconfirm()}>{$t('msg_pq_confirm_btn')}</button>
        {/if}
      </div>
    </div>
    {#if lostNoCode === 'confirm' || lostNoCode === 'wait'}
      <Notice tone="warn">{$t(lostNoCode === 'confirm' ? 'msg_pq_sec_lost_unconfirmed' : 'msg_pq_sec_lost')}</Notice>
    {/if}

    {#if view.key}
      <div class="rows">
        <div class="row">
          <span class="k">{$t('msg_pq_sec_key')}</span>
          <span class="v">{$t('msg_pq_sec_key_got', { date: date(view.key.first_seen_at) })}</span>
          <span class="v">{$t('msg_pq_sec_key_seen', { date: date(view.key.confirmed_at) })}</span>
        </div>
        <div class="row">
          <span class="k">{$t('msg_pq_sec_fingerprint')}</span>
          <code class="v fp">{fingerprint(view.key.mark)}</code>
        </div>
        {#if view.changes.length}
          <button class="row more" type="button" aria-expanded={changesOpen} onclick={() => (changesOpen = !changesOpen)}>
            <span class="k">{$t('msg_pq_sec_changes', { n: String(view.changes.length) })}</span>
            <Icon name="chevron-down" size={16} />
          </button>
          {#if changesOpen}
            <ul class="changes">
              {#each changeRows(view.changes) as row (row.id)}<li>{$t('msg_pq_sec_changed_at', { date: date(row.change.at) })}</li>{/each}
            </ul>
          {/if}
        {/if}
      </div>

      {#if view.code?.length}
        {#if check === 'lost'}<Notice tone="warn">{$t('msg_pq_sec_lost')}</Notice>{/if}
        <div class="code-row">
          <div class="code-text">
            <span class="k">{$t('msg_pq_sec_code')}</span>
            <span class="state {check}">
              {#if check === 'verified'}<Icon name="check" size={14} />{$t('msg_pq_sec_verified', { date: date(view.verified_at ?? 0).replace(/ /g, '\u00a0') })}
              {:else}{$t('msg_pq_sec_unverified')}{/if}
            </span>
          </div>
          <button class="btn btn-sm" class:btn-primary={check !== 'verified'} class:btn-ghost={check === 'verified'} type="button" onclick={() => (codeOpen = true)}>
            <Icon name="qr-code" size={16} />{$t('msg_pq_sec_verify')}
          </button>
        </div>
      {/if}
    {/if}
  </section>

  {#if codeOpen}
    <SafetyCode bind:open={codeOpen} {peer} {name} {view} onchanged={() => void pqStore.loadPeerView(peer)} />
  {/if}
{/if}

<style>
  .sec { display: flex; flex-direction: column; gap: var(--sp-3); min-width: 0; padding: var(--sp-3); border-radius: var(--radius-lg); }
  .label { font-size: var(--fs-base); font-weight: var(--fw-bold); color: var(--text); }
  .way { display: flex; align-items: flex-start; gap: var(--sp-2); color: var(--text-3); }
  .way.on { color: var(--accent-text); }
  .way :global(svg) { flex: none; margin-top: 1px; }
  .way-text { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .way-title { font-size: var(--fs-sm); font-weight: var(--fw-bold); color: var(--text); }
  .hint { font-size: var(--fs-xs); line-height: var(--lh-snug); color: var(--text-3); }
  .confirm { align-self: flex-start; margin-top: var(--sp-2); }
  .rows { display: flex; flex-direction: column; gap: var(--sp-2); padding-top: var(--sp-3); border-top: 1px solid var(--border-2); }
  .row { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .k { font-size: var(--fs-xs); font-weight: var(--fw-bold); color: var(--text-2); }
  .v { font-size: var(--fs-sm); color: var(--text); overflow-wrap: anywhere; }
  .fp { font-family: var(--font-mono); letter-spacing: 0.04em; }
  .more { flex-direction: row; align-items: center; justify-content: space-between; padding: 0; background: none; border: 0; cursor: pointer; font: inherit; color: var(--text-2); text-align: left; }
  .more[aria-expanded='true'] :global(svg) { transform: rotate(180deg); }
  .changes { margin: 0; padding-left: var(--sp-4); font-size: var(--fs-xs); color: var(--text-2); display: flex; flex-direction: column; gap: 2px; }
  .code-row { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--sp-2) var(--sp-3); padding-top: var(--sp-3); border-top: 1px solid var(--border-2); }
  .code-text { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .state { display: inline-flex; align-items: center; gap: var(--sp-1); font-size: var(--fs-sm); color: var(--text-3); }
  .state.verified { color: var(--success-text); }
  .code-row .btn { flex: none; gap: var(--sp-1); }
</style>
