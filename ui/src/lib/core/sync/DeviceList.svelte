<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The devices of the vault, one list for the computer and the phone (decision D31, platform-spec 9.8): the name
  (or «Device xxxxxxxx»), «this device», whether it holds the protection key, its last sign of life, «Confirm» for
  one that does not, «Remove» for the others. «Remove» only takes it off the list: its data stays in the vault, it
  comes back if it writes again, and it is not cut off (that takes the key made anew and the vault re-created, said
  in the question). Opening this list asks the host for fresh cards once; it never asks again by itself.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import Pill from '$lib/core/ui/Pill.svelte';
  import { goto } from '$app/navigation';
  import { ask } from '$lib/core/ui/confirm.svelte';
  import { api, type StorageDevice, type SyncStatus } from '$lib/core/api';
  import { t, locale } from '$lib/core/i18n';
  import { formatEpochDate } from '$lib/core/utils';
  import {
    canRemove, confirmHref, deviceRows, forgetRefusalKey, holdsKey, keyChip, lastActive, shortId,
    type DeviceRow,
  } from '$lib/core/sync/devices';

  let {
    devices,
    onstatus,
    cutOffHref = null,
  }: {
    /** `storage_devices` of the status the page holds. */
    devices: StorageDevice[];
    /** A fresher status (the fresh read on opening, or the answer of a removal): the page keeps it. */
    onstatus: (s: SyncStatus) => void;
    /** Where the key is made anew and the vault re-created, when this page has that way; the dialog and the footer name it. */
    cutOffHref?: string | null;
  } = $props();

  let error = $state('');
  let busy = $state<string | null>(null);

  const rows = $derived(deviceRows(devices));

  onMount(() => {
    // Once, on opening: the cards are read again; the status without it comes from the cache.
    api.sync.status(true).then(onstatus).catch(() => {});
  });

  const name = (r: DeviceRow) => r.device.name || $t('settings_sync_dev_named', { id: shortId(r.device.id) });

  /** Another device is confirmed from here by its code: say what to do on that device before leaving for the scanner. */
  async function confirmOther(href: string) {
    const go = await ask({
      title: $t('settings_sync_dev_confirm'),
      message: $t('settings_sync_dev_confirm_other'),
      confirmLabel: $t('settings_sync_dev_confirm_go'),
      variant: 'primary',
    });
    if (go) await goto(href);
  }

  async function remove(r: DeviceRow) {
    error = '';
    const yes = await ask({
      title: $t('settings_sync_dev_remove_title'),
      message: `${$t('settings_sync_dev_remove_text')}\n\n${$t('settings_sync_dev_remove_cut')}`,
      confirmLabel: $t('settings_sync_dev_remove'),
      variant: 'danger',
      icon: 'trash-2',
    });
    if (!yes) return;
    busy = r.device.id;
    try {
      onstatus(await api.sync.deviceForget(r.device.id, true));
    } catch (e) {
      error = $t(forgetRefusalKey(e));
    } finally {
      busy = null;
    }
  }
</script>

<div class="devices">
  {#if rows.length === 0}
    <p class="empty">{$t('settings_sync_dev_empty')}</p>
  {/if}
  {#each rows as r (r.device.id)}
    {@const chip = keyChip(r.device)}
    {@const active = lastActive(r.device)}
    {@const confirm = confirmHref(r)}
    <div class="device" class:carried={r.kind === 'carried'}>
      <div class="head">
        <span class="name">{r.kind === 'carried' ? $t('settings_sync_dev_carried') : name(r)}</span>
        {#if r.device.own}<Pill text={$t('settings_sync_device_id')} tone="accent" />{/if}
        {#if r.kind === 'device'}<Pill text={$t(chip.key)} tone={chip.tone === 'ok' ? 'ok' : chip.tone === 'warn' ? 'warn' : 'neutral'} />{/if}
      </div>
      {#if r.kind === 'former'}<div class="meta">{$t('settings_sync_dev_former')}</div>{/if}
      {#if r.kind !== 'carried'}
        {#if r.device.name || active}
          <div class="meta">
            {#if r.device.name}<span class="mono">{shortId(r.device.id)}</span>{/if}
            {#if active}<span>{r.device.name ? ' · ' : ''}{$t('settings_sync_dev_active', { date: formatEpochDate(active, $locale) })}</span>{/if}
          </div>
        {/if}
      {/if}
      {#if holdsKey(r)}<div class="meta">{$t('settings_sync_dev_confirmed_note')}</div>{/if}
      {#if confirm || canRemove(r)}
        <div class="actions">
          {#if confirm && r.device.own}
            <a class="btn btn-ghost btn-sm" href={confirm}>{$t('settings_sync_dev_confirm')}</a>
          {:else if confirm}
            <button type="button" class="btn btn-ghost btn-sm" onclick={() => confirmOther(confirm)}>{$t('settings_sync_dev_confirm')}</button>
          {/if}
          {#if canRemove(r)}
            <button type="button" class="btn btn-danger-soft btn-sm" disabled={busy !== null} onclick={() => remove(r)}>{$t('settings_sync_dev_remove')}</button>
          {/if}
        </div>
      {/if}
    </div>
  {/each}
  {#if error}<Notice tone="danger">{error}</Notice>{/if}
  {#if cutOffHref}
    <a class="cut" href={cutOffHref}>{$t('settings_sync_dev_cut_link')}</a>
  {/if}
</div>

<style>
  .devices { display: flex; flex-direction: column; gap: var(--sp-2); padding: var(--sp-2) 0; }
  .device { display: flex; flex-direction: column; gap: var(--sp-1); padding: var(--sp-2) var(--sp-3); border: 1px solid var(--border); border-radius: var(--r-md, 10px); }
  .head { display: flex; flex-wrap: wrap; align-items: center; gap: var(--sp-2); }
  .name { font-weight: 600; color: var(--text); overflow-wrap: anywhere; }
  .meta { font-size: var(--fs-sm); color: var(--text-3); line-height: var(--lh-snug); }
  .mono { font-family: var(--font-mono, monospace); }
  .actions { display: flex; gap: var(--sp-2); margin-top: var(--sp-1); }
  .empty { margin: 0; font-size: var(--fs-sm); color: var(--text-3); }
  .carried .name { font-weight: 500; color: var(--text-2); }
  .cut { font-size: var(--fs-sm); color: var(--accent); text-decoration: none; padding: var(--sp-1) 0; }
</style>
