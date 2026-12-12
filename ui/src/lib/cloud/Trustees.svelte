<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Доверенные люди» (cloud-recovery.md §8.1, §8.3, §11): the picker of 3 to
  7 approved contacts and the threshold k, the warning, the state of each
  person («доставлено / не доставлено / проверено N дней назад»), who cannot
  be added yet (an app before the protection: variant A), «Заменить»,
  «Проверить», «Выключить». The shares go in Rust (`cloud_trustees_setup`).
-->
<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import Pill from '$lib/core/ui/Pill.svelte';
  import { t, locale } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { dateOf } from '$lib/cloud/account';
  import Actions from '$lib/cloud/Actions.svelte';
  import Avatar from '$lib/cloud/Avatar.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import ReissueForShares from '$lib/cloud/ReissueForShares.svelte';
  import { cloudApi, type CloudRecoveryKeyStatus } from '$lib/cloud/api';
  import { forcesReissue, needsReissueFirst } from '$lib/cloud/accessWords';
  import { daysBetween, MAX_PEOPLE, MIN_PEOPLE, needUpdateNames, pickMark, sharesSent, showsDelivery, socialErrorKey, staleNotice, trusteeMark, TrusteesStore } from '$lib/cloud/social.svelte';

  const store = new TrusteesStore();
  /** The words in force carry the secret of the account: new words «for the trusted people» come first (D25). Read on entering only: it is not an alarm. */
  let recovery = $state<CloudRecoveryKeyStatus | null>(null);
  let reissueFirst = $state(false);
  /** The screen of the new words is open: forced while no set stands, offered (with a way back) while one does. */
  let reissueOpen = $state(false);
  let picking = $state(false);
  let confirmingOff = $state(false);
  let saved = $state(false);
  let stop: (() => void) | null = null;
  const now = Math.floor(Date.now() / 1000);

  const errorText = $derived.by(() => {
    const key = socialErrorKey(store.error);
    return key ? $t(key) : (store.error?.message ?? '');
  });
  const stale = $derived(staleNotice(store.status));
  /** Who cannot be added yet: an app before the protection of the account (variant A). */
  const updateNames = $derived(needUpdateNames(store.approved, store.needUpdate));
  const n = $derived(store.chosen.length);
  const ks = $derived(Array.from({ length: Math.max(0, n - 1) }, (_, i) => i + 2));

  onMount(() => {
    void (async () => {
      recovery = await cloudApi.recoveryStatus().catch(() => null);
      reissueFirst = needsReissueFirst(recovery, null);
      await store.load();
      // Only the picker of a first set waits for the new words; a set that stands keeps its list, Check, Replace and Turn off.
      if (forcesReissue(recovery, store.status.configured)) reissueOpen = true;
      else if (!store.status.configured) startPicking();
    })();
    void store.listen().then((s) => (stop = s));
  });
  onDestroy(() => stop?.());

  function startPicking() {
    store.startFromStatus();
    saved = false;
    picking = true;
  }

  async function save() {
    if (await store.save()) {
      picking = false;
      saved = true;
    } else if (needsReissueFirst(null, store.error)) {
      // The setup was refused although the status did not say so: the same step, then the people again.
      store.error = null;
      reissueFirst = true;
      reissueOpen = true;
    }
  }

  /** The new words are in force: a first set is picked under them; a set that stands was already given its new shares in place, so the list comes back. */
  async function reissued() {
    recovery = await cloudApi.recoveryStatus().catch(() => null);
    reissueFirst = false;
    reissueOpen = false;
    if (!store.status.configured) startPicking();
    else picking = false;
  }

  async function turnOff() {
    confirmingOff = false;
    if (await store.disable()) {
      saved = false;
      startPicking();
    }
  }
</script>

{#if reissueOpen}
  <ReissueForShares ondone={reissued} onback={store.status.configured ? () => { reissueOpen = false; picking = false; } : undefined} />
{:else if picking}
  <p class="text">{$t('cloud_trustees_intro', { k: String(store.k) })}</p>
  {#if store.approved.length < MIN_PEOPLE}
    <Notice tone="warn">{$t('cloud_trustees_none_approved')}</Notice>
  {/if}
  {#if store.approved.length > 0}
    <div class="block">
      <div class="label-row">
        <span class="section-label">{$t('cloud_trustees_people')}</span>
        <span class="count" class:ok={n >= MIN_PEOPLE && n <= MAX_PEOPLE}>{$t('cloud_trustees_chosen_of', { n: String(n), min: String(MIN_PEOPLE), max: String(MAX_PEOPLE) })}</span>
      </div>
      <ul class="people">
        {#each store.approved as c (c.pubkey)}
          {@const on = store.chosen.includes(c.pubkey)}
          {@const mark = pickMark(store.needUpdate, c.pubkey)}
          <li>
            <label class="person pick" class:on>
              <Avatar name={c.name} />
              <span class="id">
                <span class="name">{c.name}</span>
                {#if mark}<Pill tone="warn">{$t(mark)}</Pill>{/if}
              </span>
              <input type="checkbox" checked={on} onchange={() => store.toggle(c.pubkey)} disabled={store.busy || (!on && n >= MAX_PEOPLE)} />
            </label>
          </li>
        {/each}
      </ul>
    </div>
  {/if}
  {#if updateNames.length > 0}
    <Notice tone="warn">{$t('cloud_trustees_need_update', { names: updateNames.join(', ') })}</Notice>
  {/if}
  {#if n >= 2}
    <div class="block">
      <span class="section-label">{$t('cloud_trustees_threshold_label')}</span>
      <div class="seg" role="radiogroup" aria-label={$t('cloud_trustees_threshold_label')}>
        {#each ks as k (k)}
          <button class="seg-btn" class:active={store.k === k} type="button" role="radio" aria-checked={store.k === k} disabled={store.busy} onclick={() => (store.k = k)}>
            {$t('cloud_trustees_k_of_n', { k: String(k), n: String(n) })}
          </button>
        {/each}
      </div>
    </div>
    <Notice tone="warn">{$t('cloud_trustees_warning', { k: String(store.k), n: String(n) })}</Notice>
  {/if}
  {#if errorText}<Notice tone="danger">{errorText}</Notice>{/if}
  <Actions>
    {#if store.status.configured}
      <button class="btn btn-ghost" type="button" disabled={store.busy} onclick={() => (picking = false)}>{$t('common_back')}</button>
    {/if}
    <button class="btn btn-primary" type="button" disabled={store.busy || !store.ready} onclick={save}>
      {store.busy ? $t('cloud_trustees_saving') : $t('cloud_trustees_save')}
    </button>
  </Actions>
{:else}
  {#if reissueFirst}
    <!-- A quiet offer: the set stands, and nothing here is blocked by it. -->
    <Notice tone="info">{$t('cloud_trustees_reissue_note')}
      {#snippet action()}<button class="btn btn-ghost btn-sm" type="button" onclick={() => (reissueOpen = true)}>{$t('cloud_vault_remedy_reissue_go')}</button>{/snippet}
    </Notice>
  {/if}
  {#if stale}
    <!-- A set that nothing is sent for: why, and the way on the contract allows (turn off again, or set up again). -->
    <Notice tone="warn">{$t(stale.key)}{#if stale.hint}{' '}{$t('cloud_trustees_stale_hint')}{/if}
      {#snippet action()}
        {#if stale.action === 'disable'}
          <button class="btn btn-ghost btn-sm" type="button" disabled={store.busy} onclick={() => (confirmingOff = true)}>{$t('cloud_trustees_disable')}</button>
        {:else}
          <button class="btn btn-ghost btn-sm" type="button" disabled={store.busy} onclick={startPicking}>{$t('cloud_trustees_missing')}</button>
        {/if}
      {/snippet}
    </Notice>
  {/if}
  {#if saved && sharesSent(store.status)}<Notice tone="ok">{$t('cloud_trustees_saved')}</Notice>{/if}
  <div class="summary">
    <div class="stat">
      <span class="value">{$t('cloud_trustees_k_of_n', { k: String(store.status.k), n: String(store.status.n) })}</span>
      <span class="label">{$t('cloud_trustees_stat_need')}</span>
    </div>
    {#if showsDelivery(store.status)}
      <div class="stat">
        <span class="value" class:bad={store.status.acked < store.status.n}>{store.status.acked}/{store.status.n}</span>
        <span class="label">{$t('cloud_trustees_stat_delivered')}</span>
      </div>
      <div class="stat">
        <span class="value">{store.status.checked_at !== null ? `${store.status.alive}/${store.status.n}` : '—'}</span>
        <span class="label">
          {store.status.checked_at !== null ? $t('cloud_trustees_checked', { days: String(daysBetween(store.status.checked_at, now)) }) : $t('cloud_trustees_stat_unchecked')}
        </span>
      </div>
    {/if}
  </div>
  <ul class="people">
    {#each store.status.people as p (p.pubkey)}
      {@const mark = trusteeMark(store.status, p)}
      <li class="person">
        <Avatar name={p.name} />
        <div class="id">
          <span class="name">{p.name}</span>
          {#if mark}
            <Pill tone={mark.tone}>
              {$t(mark.key)}{#if p.checked_at !== null} · {dateOf(p.checked_at, $locale)}{/if}
            </Pill>
          {/if}
        </div>
        <button class="btn btn-ghost btn-sm" type="button" disabled={store.busy} onclick={() => { store.replace(p.pubkey); picking = true; }}>
          {$t('cloud_trustees_replace')}
        </button>
      </li>
    {/each}
  </ul>
  {#if errorText}<Notice tone="danger">{errorText}</Notice>{/if}
  {#if confirmingOff}
    <Notice tone="danger">{$t('cloud_trustees_disable_confirm')}</Notice>
    <Actions>
      <button class="btn btn-ghost" type="button" onclick={() => (confirmingOff = false)}>{$t('common_cancel')}</button>
      <button class="btn btn-danger" type="button" disabled={store.busy} onclick={turnOff}>{$t('cloud_trustees_disable')}</button>
    </Actions>
  {:else}
    <Actions>
      <button class="btn btn-ghost off" type="button" disabled={store.busy} onclick={() => (confirmingOff = true)}>{$t('cloud_trustees_disable')}</button>
      <button class="btn btn-ghost" type="button" disabled={store.busy} onclick={() => store.check()}>
        <Icon name="refresh-cw" size={14} />{$t('cloud_trustees_check')}
      </button>
      <button class="btn btn-primary" type="button" disabled={store.busy} onclick={startPicking}>{$t('cloud_trustees_change')}</button>
    </Actions>
  {/if}
{/if}

<style>
  .block { display: flex; flex-direction: column; gap: var(--sp-2); }
  .text { margin: 0; color: var(--text-2); font-size: var(--fs-base); line-height: var(--lh-base); }
  .label-row { display: flex; align-items: baseline; justify-content: space-between; gap: var(--sp-2); }
  .count { font-size: var(--fs-xs); color: var(--text-3); }
  .count.ok { color: var(--success-text); }
  .people { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: var(--sp-2); }
  .person {
    display: flex; align-items: center; gap: var(--sp-3); min-height: 56px; padding: var(--sp-2) var(--sp-3);
    border-radius: var(--radius-md); border: 1px solid var(--border); background: var(--surface-2);
  }
  .pick { cursor: pointer; }
  .pick.on { border-color: var(--accent-border); background: var(--accent-tint); }
  .name { flex: 1; min-width: 0; font-size: var(--fs-base); font-weight: var(--fw-semibold); color: var(--text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .id { flex: 1; min-width: 0; display: flex; flex-direction: column; align-items: flex-start; gap: 4px; }
  .id .name { flex: none; max-width: 100%; }
  .seg { align-self: flex-start; flex-wrap: wrap; }
  .summary { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: var(--sp-2); }
  .stat { display: flex; flex-direction: column; gap: 2px; padding: var(--sp-3); border-radius: var(--radius-md); background: var(--surface-2); border: 1px solid var(--border); min-width: 0; }
  .value { font-size: var(--fs-lg); font-weight: var(--fw-bold); color: var(--text); }
  .value.bad { color: var(--danger-text); }
  .label { font-size: var(--fs-xs); color: var(--text-2); line-height: var(--lh-snug); }
  .off { color: var(--danger-text); }
</style>
