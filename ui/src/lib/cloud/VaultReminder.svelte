<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The last step of the move to post-quantum protection, at the top of the settings and of the page of sync (row 233 of
  §11 of internal/pq-plan.md, `ModuleDef.settingsNotice`): a vault made before 5.3.0 is still to be re-encrypted. The
  button leads to the card of the vault, which asks its own confirmation at once: one way to start, the card's, whose
  course the person then sees. New words first where the remedy says so (row 230); a line alone where they are issued
  on another device. Whether the other devices are updated is said from their cards in the list of sync.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { t, type TranslationKey } from '$lib/core/i18n';
  import { api, type StorageDevice } from '$lib/core/api';
  import { shortId } from '$lib/core/sync/devices';
  import { MOVE_HREF, WORDS_HREF, devicesState, moveReminder } from '$lib/cloud/moveReminder.svelte';

  let devices = $state<StorageDevice[] | null>(null);

  onMount(() => {
    // The list as the status of sync keeps it: no fresh read of the cards for a line of the settings.
    api.sync
      .status()
      .then((s) => (devices = s.joined ? s.storage_devices : null))
      .catch(() => {});
  });

  const way = $derived(moveReminder.way);
  const others = $derived(devicesState(devices));
  const name = (d: StorageDevice) => d.name || $t('settings_sync_dev_named', { id: shortId(d.id) });
  /** The line under the first one: what to do before, or that nothing is in the way now. */
  const line = $derived.by((): { key: TranslationKey; names?: string } => {
    if (way === 'words') return { key: 'cloud_vault_remedy_reissue' };
    if (way === 'words_elsewhere') return { key: 'cloud_vault_remedy_reissue_elsewhere' };
    if (!others) return { key: 'cloud_vault_recreate_update' };
    if (others.all) return { key: 'cloud_move_all_updated' };
    return { key: 'cloud_move_update_first', names: others.behind.map(name).join(', ') };
  });
</script>

{#snippet button()}
  {#if way === 'recreate'}
    <button class="btn btn-primary btn-sm" type="button" onclick={() => goto(MOVE_HREF)}>{$t('cloud_vault_recreate_go')}</button>
  {:else}
    <button class="btn btn-primary btn-sm" type="button" onclick={() => goto(WORDS_HREF)}>{$t('cloud_vault_remedy_reissue_go')}</button>
  {/if}
{/snippet}

{#if way}
  <!-- Where the words are issued on another device, a line alone: nothing to press here. -->
  <Notice tone="info" icon="shield-check" action={way === 'words_elsewhere' ? undefined : button}>
    <b>{$t('cloud_move_left')}</b>
    <span class="line">{$t(line.key, { names: line.names ?? '' })}</span>
  </Notice>
{/if}

<style>
  b { font-weight: var(--fw-semibold); }
  .line { display: block; margin-top: var(--sp-1); color: var(--text-2); }
</style>
