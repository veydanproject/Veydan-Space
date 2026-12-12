<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The last step of the move to post-quantum protection, at the top of the settings and of the page of sync (row 233 of
  §11 of internal/pq-plan.md, `ModuleDef.settingsNotice`): a vault made before 5.3.0 is still to be re-encrypted. The
  button leads to the card of the vault, which asks its own confirmation at once: one way to start, the card's, whose
  course the person then sees. New words first where the remedy says so (row 230); a line alone where they are issued
  on another device, with «New seed phrase» only where words issued here let this device re-encrypt the vault (№13 of
  the review of 2026-12-12). With trusted people set up on this device, the four steps in place of both, «Start»
  leading to the first one not done (№12 of that review). Whether the other devices are updated is said from their
  cards in the list of sync.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { t, type TranslationKey } from '$lib/core/i18n';
  import { api, type StorageDevice } from '$lib/core/api';
  import { shortId } from '$lib/core/sync/devices';
  import { MOVE_HREF, WORDS_HREF, devicesState, moveReminder } from '$lib/cloud/moveReminder.svelte';
  import { EVERY_KIND, TRUSTEES_HREF, elsewhereLines, stepWay, trustedStep } from '$lib/cloud/vaultWords';
  import TrustedSteps from '$lib/cloud/TrustedSteps.svelte';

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
  /** With `words_elsewhere`: what is said, and whether a new seed phrase is offered here (№13). */
  const elsewhere = $derived(way === 'words_elsewhere' && moveReminder.status ? elsewhereLines(moveReminder.status, EVERY_KIND) : null);
  /** The lines under the first one: what to do before, or that nothing is in the way now. */
  const lines = $derived.by((): { key: TranslationKey; names?: string }[] => {
    if (way === 'words') return [{ key: 'cloud_vault_remedy_reissue' }];
    if (elsewhere) return elsewhere.keys.map((key) => ({ key }));
    if (!others) return [{ key: 'cloud_vault_recreate_update' }];
    if (others.all) return [{ key: 'cloud_move_all_updated' }];
    return [{ key: 'cloud_move_update_first', names: others.behind.map(name).join(', ') }];
  });
  /** The first of the four steps not done, while they stand (№12). */
  const step = $derived(way === 'steps' ? trustedStep(moveReminder.status) : null);
  const HREFS = { trustees: TRUSTEES_HREF, words: WORDS_HREF, recreate: MOVE_HREF } as const;
</script>

{#snippet button()}
  {#if way === 'recreate'}
    <button class="btn btn-primary btn-sm" type="button" onclick={() => goto(MOVE_HREF)}>{$t('cloud_vault_recreate_go')}</button>
  {:else}
    <button class="btn btn-primary btn-sm" type="button" onclick={() => goto(WORDS_HREF)}>{$t('cloud_vault_remedy_reissue_go')}</button>
  {/if}
{/snippet}

{#if step}
  <TrustedSteps {step} ongo={() => goto(HREFS[stepWay(step)])} />
{:else if way && way !== 'steps'}
  <!-- Where the words are issued on another device and nothing could follow them here, a line alone: nothing to press. -->
  <Notice tone="info" icon="shield-check" action={way === 'words_elsewhere' && !elsewhere?.words ? undefined : button}>
    <b>{$t('cloud_move_left')}</b>
    {#each lines as line (line.key)}<span class="line">{$t(line.key, { names: line.names ?? '' })}</span>{/each}
  </Notice>
{/if}

<style>
  b { font-weight: var(--fw-semibold); }
  .line { display: block; margin-top: var(--sp-1); color: var(--text-2); }
</style>
