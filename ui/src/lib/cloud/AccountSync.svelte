<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- Sync on the page «Account»: where the data of this device goes and whether it does, and the devices the storage knows. The row leads to the settings of sync, where the storage is chosen and connected: this page only says how it stands. -->
<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type SyncConfig, type SyncStatus } from '$lib/core/api';
  import { t, locale, countKey, type TranslationKey } from '$lib/core/i18n';
  import { SYNC_HREF } from '$lib/core/onboarding/setup';
  import { formatDateTime } from '$lib/core/utils';
  import NavRow from '$lib/core/ui/NavRow.svelte';
  import DeviceList from '$lib/core/sync/DeviceList.svelte';
  import { deviceRows, shortId } from '$lib/core/sync/devices';
  import RowList from '$lib/cloud/RowList.svelte';
  import VaultCard from '$lib/cloud/VaultCard.svelte';

  /** The anchor of the block (`?section=sync` of the page «Account»); none inside the settings, whose own section is #sync. */
  /** `askStart`: the reminder of the settings led here, the card of the vault asks the confirmation of a re-encryption at once. */
  let { anchor = 'sync', onwords, visible = true, askStart = false }: { anchor?: string; onwords?: () => void; visible?: boolean; askStart?: boolean } = $props();

  let status = $state<SyncStatus | null>(null);
  let cfg = $state<SyncConfig | null>(null);

  onMount(() => {
    void (async () => {
      try {
        [status, cfg] = await Promise.all([api.sync.status(), api.sync.getConfig()]);
      } catch {
        // A product whose sync does not answer: the row still leads to its settings.
      }
    })();
    // Each cycle that starts or ends is told (`sync://status`): the row says «syncing» and the time of the last one as
    // they change, not as they stood when the page opened (QA 2026-12-10, R4-4).
    let live = true;
    let stop: (() => void) | null = null;
    void (async () => {
      if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
      const { listen } = await import('@tauri-apps/api/event');
      const un = await listen('sync://status', () => {
        api.sync
          .status()
          .then((s) => (status = s))
          .catch(() => {});
      });
      if (live) stop = un;
      else un();
    })();
    return () => {
      live = false;
      stop?.();
    };
  });

  const BACKENDS: Record<string, TranslationKey> = {
    cloud: 'settings_sync_backend_cloud',
    s3: 'settings_sync_backend_s3',
    webdav: 'settings_sync_backend_webdav',
    folder: 'settings_sync_backend_folder',
  };

  const line = $derived.by(() => {
    // Not asked yet: nothing is said, so the row does not say «not connected» for a moment.
    if (!status) return '';
    if (!status.joined) return $t('cloud_account_sync_off');
    const where = cfg && BACKENDS[cfg.backend] ? $t(BACKENDS[cfg.backend]) : '';
    const when = status.running
      ? $t('settings_sync_running')
      : status.last_run
        ? $t('cloud_account_sync_last', { when: formatDateTime(status.last_run, $locale) })
        : '';
    return [where, when].filter(Boolean).join(' · ');
  });
  let devicesOpen = $state(false);
  const devices = $derived(
    deviceRows(status?.joined ? status.storage_devices : [])
      .filter((r) => r.kind === 'device')
      .map((r) => r.device.name || $t('settings_sync_dev_named', { id: shortId(r.device.id) }))
      .join(', '),
  );
  /** What the last clean of the storage removed: the blobs and the chunked files, once a clean has run. */
  const freed = $derived(status?.joined && status.gc_last ? (status.blobs_removed_last_gc ?? 0) + (status.lf_removed_last_gc ?? 0) : null);
</script>

<RowList label={$t('settings_sync_section')} id={anchor || undefined}>
  <NavRow variant="list" icon={status?.joined ? 'refresh-cw' : 'cloud'} title={$t('settings_sync_backend')} sub={line} href={SYNC_HREF} tone={status && !status.joined ? 'warn' : undefined} />
  {#if devices}
    <NavRow variant="list" icon="smartphone" title={$t('settings_sync_storage_devices')} sub={devices} onclick={() => (devicesOpen = !devicesOpen)} />
  {/if}
  {#if devicesOpen && status?.joined}
    <DeviceList devices={status.storage_devices} onstatus={(s) => (status = s)} />
  {/if}
  {#if freed !== null}
    <NavRow variant="list" icon="trash-2" title={$t('cloud_account_sync_freed')} sub={$t(countKey('cloud_account_sync_freed_n', freed, $locale), { n: String(freed) })} />
  {/if}
</RowList>

<VaultCard {onwords} {visible} {askStart} />
