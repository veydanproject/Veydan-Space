<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { toast } from '$lib/core/ui/toast.svelte';
  import { ask } from '$lib/core/ui/confirm.svelte';
  import { onMount, untrack } from 'svelte';
  import Icon from '$lib/core/Icon.svelte';
  import { api, formatError, onSyncProgress, onSyncStatus, syncProgressText, type SyncConfig, type SyncProbe, type SyncProgress, type SyncStatus } from '$lib/core/mobile/api';
  import { t, locale } from '$lib/core/mobile/i18n';
  import { isNoVault, isVaultGone, joinErrorKey, lastErrorKey, storageAnswerKey } from '$lib/core/join-error';
  import { joinsByItself } from '$lib/core/sync/accountSwitch';
  import { LARGE_FILE_LIMITS, largeFilePeakMib } from '$lib/core/api';
  import { registry } from '$lib/core/registry';
  import { directory } from '$lib/core/directory';
  import { formatBytes } from '$lib/core/utils';
  import { storageOf } from '$lib/core/sync/storage';
  import DeviceList from '$lib/core/sync/DeviceList.svelte';
  import SettingsNotices from '$lib/core/SettingsNotices.svelte';
  import { CUT_OFF_HREF, deviceCount } from '$lib/core/sync/devices';
  import {
    CLOUD_BACKEND, acceptCloudVault, acceptableManifest, asksForProfileFiles, fullestPool, loadCloud, usageTone, vaultWord, type CloudView,
  } from '$lib/core/sync/cloud';

  let cfg = $state<SyncConfig | null>(null);
  /** The modules' parts of this form (the notes' attachment policy), saved with it. */
  /** Large-file transfer applies where a module syncs files (notes' attachments, profile files). */
  const syncsFiles = registry.modules.some((m) => m.syncsFiles);
  const blocks = registry.settings().filter((sec) => sec.into === 'sync' && (sec.visible?.() ?? true));
  let blockRefs = $state<Record<string, unknown>>({});

  const clampNum = (raw: string, [lo, hi]: readonly [number, number]) => Math.min(hi, Math.max(lo, Math.floor(Number(raw) || lo)));
  let status = $state<SyncStatus | null>(null);
  let devicesOpen = $state(false);
  let probe = $state<SyncProbe | null>(null);
  let progress = $state<SyncProgress | null>(null);
  let passphrase = $state('');
  let busy = $state(false);
  /** The check or the connection under way: its button shows it turning, for it takes seconds (the key of the vault, the storage). */
  let working = $state<'probe' | 'create' | 'join' | null>(null);
  let error = $state('');
  /** A join refused with `vault_downgraded`: the manifest the person may say is theirs. */
  let accept = $state<string | null>(null);
  /** The same for a joined device whose cycle stands refused so (the last error of the cycle). */
  let standing = $state<string | null>(null);
  let saveState = $state<'idle' | 'saving' | 'saved'>('idle');
  let saveResetTimer: ReturnType<typeof setTimeout>;
  let syncBtnState = $state<'idle' | 'syncing' | 'done'>('idle');
  let syncResetTimer: ReturnType<typeof setTimeout>;

  const running = $derived(!!status?.running);
  const progressLine = $derived(progress ? syncProgressText($t, progress) : '');
  const syncVisual = $derived(
    syncBtnState === 'done' ? 'done'
      : running || syncBtnState === 'syncing' ? 'syncing'
        : 'idle',
  );

  /** Veydan Cloud as the module cloud tells it; nothing where the module is off. */
  let cloud = $state<CloudView>({ choice: 'none', plan: null, usage: null });
  const onCloud = $derived(cfg?.backend === CLOUD_BACKEND);
  // Offered with an account; kept among the choices while it is the backend in use.
  const cloudOffered = $derived(cloud.choice === 'option' || onCloud);
  const fullest = $derived(fullestPool(cloud.usage));
  const tone = $derived(fullest ? usageTone(fullest.level) : 'none');
  const usageLine = $derived.by(() => {
    if (!fullest || tone === 'none') return '';
    const args = { used: formatBytes(fullest.used), limit: formatBytes(fullest.limit), percent: String(fullest.percent) };
    if (tone === 'full') return $t('settings_sync_cloud_full', args);
    if (tone === 'warn') return $t('settings_sync_cloud_almost_full', args);
    return $t('settings_sync_cloud_used', args);
  });

  function chooseBackend(next: string) {
    if (!cfg || next === cfg.backend) return;
    // The free plan: the files of profiles stay off until the user says yes (plan 4.7).
    if (asksForProfileFiles(next, cloud.plan)) cfg.profile_files = false;
    cfg.backend = next;
    // What was found in the other storage says nothing of this one.
    probe = null;
  }

  const intervals = [30, 60, 300, 900, 3600];

  const showToast = (msg: string) => toast.success(msg);

  function intervalLabel(sec: number): string {
    return sec < 60 ? $t('sync_interval_sec', { n: String(sec) }) : $t('sync_interval_min', { n: String(sec / 60) });
  }

  function formatTime(iso: string | null): string {
    if (!iso) return $t('notes_sync_never');
    return new Date(iso).toLocaleString($locale, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
  }

  /** The config as it is saved: the storage a joined device syncs through. */
  let stored: SyncConfig | null = null;

  async function loadConfig() {
    cfg = await api.sync.getConfig();
    stored = $state.snapshot(cfg);
  }

  async function load() {
    try {
      [, status] = await Promise.all([loadConfig(), api.sync.status()]);
    } catch (e) {
      error = formatError(e);
    }
  }

  /** The form as it is, to the settings: the config and the modules' parts. */
  async function store() {
    if (cfg) {
      await api.sync.setConfig(cfg);
      stored = $state.snapshot(cfg);
    }
    await saveBlocks();
  }

  async function saveBlocks() {
    for (const block of Object.values(blockRefs) as ({ save?: () => Promise<void> } | undefined)[]) await block?.save?.();
  }

  /** Saves the form. False where the device still syncs as before, or has only now got its vault: nothing is to follow. */
  async function save(): Promise<boolean> {
    if (!cfg || !status?.joined || !stored || storageOf(cfg) === storageOf(stored)) {
      await store();
      return true;
    }
    const go = await changeStorage();
    await saveBlocks();
    return go;
  }

  /**
   * The form of a joined device names another storage. The device is bound
   * to the vault of the old one: saved alone, the new storage would leave
   * sync looking there for a vault that is not there. So the device leaves
   * its vault and takes the one of the new storage, created where there is
   * none. Veydan Cloud asks no passphrase and is finished here; another
   * storage is finished below, where the page asks for one.
   */
  async function changeStorage(): Promise<boolean> {
    if (!cfg) return false;
    const yes = await ask({
      title: $t('settings_sync_move_title'),
      message: $t('settings_sync_move_ask'),
      confirmLabel: $t('settings_sync_move_yes'),
      variant: 'primary',
    });
    if (!yes) return false;
    const found = await api.sync.changeStorage($state.snapshot(cfg));
    if (found === 'foreign') {
      error = $t('settings_sync_probe_foreign');
      return false;
    }
    await loadConfig();
    if (found === 'same') return true;
    status = await api.sync.status();
    if (cfg.backend !== CLOUD_BACKEND) {
      probe = found;
      return false;
    }
    status = found === 'vault' ? await api.sync.joinVault('') : await api.sync.createVault('');
    await loadConfig();
    showToast($t(found === 'vault' ? 'settings_sync_joined' : 'settings_sync_created'));
    return false;
  }

  /** Save the form, then run `fn`; errors land in the banner. `saving` false: `fn` saves by itself. */
  async function run(fn: () => Promise<void>, saving = true) {
    error = '';
    accept = null;
    busy = true;
    try {
      if (saving && !(await save())) return;
      await fn();
    } catch (e) {
      await fail(e);
    } finally {
      busy = false;
    }
  }

  /** `run` with the button of the work marked as turning. */
  async function work(what: 'probe' | 'create' | 'join', fn: () => Promise<void>) {
    working = what;
    try {
      await run(fn);
    } finally {
      working = null;
    }
  }

  const doProbe = () =>
    work('probe', async () => {
      probe = await api.sync.probe();
    });

  const doCreate = () =>
    work('create', async () => {
      status = await api.sync.createVault(passphrase);
      // The backend turned sync on: the form takes its config, or the next save would turn it off.
      await loadConfig();
      passphrase = '';
      probe = null;
      showToast($t('settings_sync_created'));
    });

  const doJoin = () =>
    work('join', async () => {
      status = await api.sync.joinVault(passphrase);
      await loadConfig();
      passphrase = '';
      probe = null;
      showToast($t('settings_sync_joined'));
    });

  const doSyncNow = async () => {
    if (busy || running || syncBtnState === 'syncing') return;
    error = '';
    busy = true;
    syncBtnState = 'syncing';
    clearTimeout(syncResetTimer);
    try {
      if (!(await save())) {
        syncBtnState = 'idle';
        return;
      }
      status = await api.sync.runNow();
      if (!status.running) finishSyncBtn(status.last_error);
    } catch (e) {
      await fail(e);
      syncBtnState = 'idle';
    } finally {
      busy = false;
    }
  };

  /**
   * An error into the banner. A joined device whose storage holds no vault is
   * the exception: the card of the status says it, once, with the way out.
   */
  async function fail(e: unknown) {
    if (status?.joined && isNoVault(e)) {
      status = await api.sync.status().catch(() => status);
      return;
    }
    const key = joinErrorKey(e) ?? storageAnswerKey(e);
    error = key ? $t(key) : formatError(e);
    accept = await acceptableManifest(e);
  }

  /** The last error of the cycle, always in words: the module's for its vault, else `lastErrorKey` (never the raw text). */
  function lastErrorText(message: string): string {
    if (isVaultGone(message)) return $t('settings_sync_no_vault');
    const word = vaultWord(message);
    return $t(word ? word.key : lastErrorKey(message));
  }

  // The cycle of a joined device stands refused with `vault_downgraded`: the status names the manifest for the word.
  const lastError = $derived(status?.last_error ?? null);
  $effect(() => {
    const last = lastError;
    untrack(() => {
      if (!last) standing = null;
      else void acceptableManifest(last).then((m) => (standing = lastError === last ? m : standing));
    });
  });

  /** The person's word that the vault refused with `vault_downgraded` is theirs: the join again with `accept_v1`. */
  const doAccept = (manifest: string) =>
    work('join', async () => {
      status = await acceptCloudVault(manifest);
      await loadConfig();
      probe = null;
      showToast($t('settings_sync_joined'));
    });

  function finishSyncBtn(lastError: string | null | undefined) {
    if (lastError) {
      syncBtnState = 'idle';
      return;
    }
    syncBtnState = 'done';
    clearTimeout(syncResetTimer);
    syncResetTimer = setTimeout(() => (syncBtnState = 'idle'), 1500);
  }

  /**
   * The storage of a joined device holds no vault (another account of Veydan
   * Cloud, an emptied folder): the device takes the vault of the storage it
   * is set to now, as a change of storage does — it leaves the old vault and
   * joins the one there, or creates it where there is none.
   */
  const doFixNoVault = () =>
    run(async () => {
      await changeStorage();
    }, false);

  // The form is saved once the device has left: another storage in it is never saved under the vault it leaves.
  const doLeave = () =>
    run(async () => {
      if (!(await ask({ title: $t('settings_sync_leave'), message: `${$t('settings_sync_leave_confirm')}\n\n${$t('settings_sync_leave_late')}`, confirmLabel: $t('settings_sync_leave') }))) return;
      status = await api.sync.leave();
      if (cfg) cfg.enabled = false;
      await store();
      showToast($t('settings_sync_left'));
    }, false);

  const toggleEnabled = () =>
    run(async () => {
      if (cfg) cfg.enabled = !cfg.enabled;
    });

  async function doSave() {
    if (busy || saveState === 'saving') return;
    error = '';
    busy = true;
    saveState = 'saving';
    clearTimeout(saveResetTimer);
    try {
      if (!(await save())) {
        saveState = 'idle';
        return;
      }
      saveState = 'saved';
      saveResetTimer = setTimeout(() => (saveState = 'idle'), 1500);
    } catch (e) {
      await fail(e);
      saveState = 'idle';
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    load();
    void loadCloud().then((view) => (cloud = view));
    const unStatus = onSyncStatus(() =>
      api.sync.status().then((s) => {
        status = s;
        if (!s.running) {
          progress = null;
          if (syncBtnState === 'syncing') finishSyncBtn(s.last_error);
        }
      }).catch(() => {}),
    );
    const unProgress = onSyncProgress((p) => (progress = p));
    return () => {
      clearTimeout(saveResetTimer);
      clearTimeout(syncResetTimer);
      unStatus.then((f) => f());
      unProgress.then((f) => f());
    };
  });
</script>

<div class="m-page">
  <div class="m-header">
    <a class="m-ibtn" href="/settings" aria-label={$t('common_back')}>
      <Icon name="chevron-left" size={24} />
    </a>
    <h1 class="m-title">{$t('settings_sync_section')}</h1>
  </div>

  <div class="m-body">
  <!-- What a module asks the settings to say (the last step of the move to post-quantum protection). -->
  <SettingsNotices />
  {#if error}
    <div class="m-error">{error}</div>
    {#if accept}
      {@const manifest = accept}
      <div class="m-list group">
        <div class="m-row msg">{$t('settings_sync_accept_v1_hint')}</div>
        <button type="button" class="m-row" onclick={() => doAccept(manifest)} disabled={busy}>
          <span class="m-row-label">{$t('settings_sync_accept_v1')}</span>
          <Icon name="chevron-right" size={16} />
        </button>
      </div>
    {/if}
  {/if}

  {#if cfg && status}
    {#if joinsByItself(status)}
      <!-- Another account signed in here and the device joins its vault by itself once it is online (W-2). -->
      <div class="m-list group"><div class="m-row msg">{$t('settings_sync_switch_joins_text')}</div></div>
    {/if}
    {#if status.joined}
      <div class="m-section">{$t('settings_sync_status')}</div>
      <div class="m-list group">
        <div class="m-row">
          <span class="m-row-label">{$t('settings_sync_vault_id')}</span>
          <span class="m-row-value mono">{status.vault_id?.slice(0, 12)}</span>
        </div>
        <div class="m-row">
          <span class="m-row-label">{$t('settings_sync_device_id')}</span>
          <span class="m-row-value mono">{status.device_id}</span>
        </div>
        <button type="button" class="m-row" onclick={() => (devicesOpen = !devicesOpen)}>
          <span class="m-row-label">{$t('settings_sync_storage_devices')}</span>
          <span class="m-row-value">{deviceCount(status.storage_devices)}</span>
          <Icon name={devicesOpen ? 'chevron-down' : 'chevron-right'} size={16} />
        </button>
        {#if devicesOpen}
          <DeviceList devices={status.storage_devices} onstatus={(s) => (status = s)} cutOffHref={CUT_OFF_HREF} />
        {/if}
        <div class="m-row">
          <span class="m-row-label">{$t('settings_sync_last_applied')}</span>
          <span class="m-row-value">{status.last_applied ?? 0}</span>
        </div>
        <div class="m-row">
          <span class="m-row-label">{$t('settings_sync_last_run')}</span>
          <span class="m-row-value">{running ? (progressLine || $t('settings_sync_running')) : formatTime(status.last_run)}</span>
        </div>
        {#if running && progress}
          <div class="m-row prog">
            <div class="bar"><div class="fill" style="width: {progress.percent}%"></div></div>
            <span class="prog-label">
              {progressLine}
              {#if progress.detail}<span class="prog-detail">{progress.detail}</span>{/if}
            </span>
          </div>
        {/if}
        {#if status.last_error && !running}
          <div class="m-row msg danger">{lastErrorText(status.last_error)}</div>
          {#if isVaultGone(status.last_error)}
            <button type="button" class="m-row" onclick={doFixNoVault} disabled={busy}>
              <span class="m-row-label">{$t('settings_sync_no_vault_fix')}</span>
              <Icon name="chevron-right" size={16} />
            </button>
          {:else if standing}
            {@const manifest = standing}
            <div class="m-row msg">{$t('settings_sync_accept_v1_hint')}</div>
            <button type="button" class="m-row" onclick={() => doAccept(manifest)} disabled={busy}>
              <span class="m-row-label">{$t('settings_sync_accept_v1')}</span>
              <Icon name="chevron-right" size={16} />
            </button>
          {/if}
        {:else if status.last_warning}
          <div class="m-row msg warn">{status.last_warning}</div>
        {/if}
        {#if status.first_read_pending}
          <div class="m-row msg warn">{$t('settings_sync_first_read')}</div>
        {/if}
        <button class="m-row switch" role="switch" aria-checked={cfg.enabled} onclick={toggleEnabled} disabled={busy}>
          <span class="words">
            <span class="m-row-label">{$t('settings_sync_enabled')}</span>
            <span class="sub">{$t('settings_sync_enabled_hint')}</span>
          </span>
          <span class="toggle" class:on={cfg.enabled}></span>
        </button>
      </div>

      {#if status.conflicts.length > 0}
        <div class="m-section">{$t('settings_sync_conflicts')}</div>
        <p class="m-hint">{$t('settings_sync_conflicts_hint')}</p>
        <div class="m-list group">
          {#each status.conflicts as c (c.note_id)}
            <a class="m-row" href={directory.get('note')?.href?.(c.note_id, 'conflict')}>
              <Icon name="alert-triangle" size={18} />
              <span class="m-row-label">{c.title || $t('notes_untitled')}</span>
              <span class="chev"><Icon name="chevron-right" size={16} /></span>
            </a>
          {/each}
        </div>
      {/if}

      <div class="actions group">
        <button
          class="btn action-btn"
          class:btn-primary={syncVisual !== 'done'}
          class:btn-success={syncVisual === 'done'}
          class:busy-anim={syncVisual === 'syncing'}
          class:just-done={syncVisual === 'done'}
          onclick={doSyncNow}
          disabled={busy || syncVisual === 'syncing'}
        >
          <span class="action-icon" class:spin={syncVisual === 'syncing'}>
            <Icon name={syncVisual === 'done' ? 'check' : 'refresh-cw'} size={16} />
          </span>
          {#if syncVisual === 'syncing'}
            {progress ? `${progress.percent}%` : $t('settings_sync_running')}
          {:else if syncVisual === 'done'}
            {$t('settings_sync_done')}
          {:else}
            {$t('settings_sync_now')}
          {/if}
        </button>
        <button class="btn btn-ghost danger" onclick={doLeave} disabled={busy || syncVisual === 'syncing'}>
          <Icon name="shield-off" size={16} />
          {$t('settings_sync_leave')}
        </button>
      </div>
    {/if}

    <div class="m-section">{$t('settings_sync_backend')}</div>
    <div class="seg backend group" class:three={cloudOffered}>
      {#if cloudOffered}
        <button class="seg-btn" class:active={onCloud} onclick={() => chooseBackend(CLOUD_BACKEND)}>
          {$t('settings_sync_backend_cloud')}
        </button>
      {/if}
      <button class="seg-btn" class:active={cfg.backend === 'webdav'} onclick={() => chooseBackend('webdav')}>
        {$t('settings_sync_backend_webdav')}
      </button>
      <button class="seg-btn" class:active={cfg.backend === 's3'} onclick={() => chooseBackend('s3')}>
        {$t('settings_sync_backend_s3')}
      </button>
    </div>
    {#if cloud.choice === 'activate' && !onCloud}
      <p class="m-hint">{$t('settings_sync_cloud_activate_hint')}</p>
      <a class="btn btn-ghost wide group" href="/cloud">
        <Icon name="cloud" size={16} />
        {$t('settings_sync_cloud_activate')}
      </a>
    {/if}

    {#if onCloud}
      <p class="m-hint">{$t('settings_sync_cloud_hint')}</p>
      {#if usageLine}
        <p class="m-hint" class:warn={tone !== 'quiet'}>{usageLine}</p>
      {/if}
      {#if status.joined}
        <p class="m-hint">{$t('settings_sync_cloud_move_hint')}</p>
      {/if}
    {:else if cfg.backend === 'webdav'}
      <div class="m-list group fields">
      <div class="m-field">
        <label for="dav-url">{$t('settings_sync_webdav_url')}</label>
        <input id="dav-url" type="url" bind:value={cfg.webdav.url} placeholder="https://cloud.example.com/remote.php/dav/files/user/veydan" autocomplete="off" autocapitalize="off" />
      </div>
      <div class="m-field">
        <label for="dav-user">{$t('settings_sync_webdav_username')}</label>
        <input id="dav-user" bind:value={cfg.webdav.username} autocomplete="off" autocapitalize="off" />
      </div>
      <div class="m-field">
        <label for="dav-pass">{$t('settings_sync_webdav_password')}</label>
        <input id="dav-pass" type="password" bind:value={cfg.webdav.password} placeholder={cfg.webdav.has_password && cfg.webdav.password == null ? $t('secret_stored_placeholder') : ''} autocomplete="off" />
      </div>
      </div>
    {:else}
      <div class="m-list group fields">
      <div class="m-field">
        <label for="s3-endpoint">{$t('settings_sync_s3_endpoint')}</label>
        <input id="s3-endpoint" type="url" bind:value={cfg.s3.endpoint} placeholder="https://s3.example.com" autocomplete="off" autocapitalize="off" />
      </div>
      <div class="two">
        <div class="m-field">
          <label for="s3-bucket">{$t('settings_sync_s3_bucket')}</label>
          <input id="s3-bucket" bind:value={cfg.s3.bucket} autocomplete="off" autocapitalize="off" />
        </div>
        <div class="m-field">
          <label for="s3-region">{$t('settings_sync_s3_region')}</label>
          <input id="s3-region" bind:value={cfg.s3.region} placeholder="us-east-1" autocomplete="off" autocapitalize="off" />
        </div>
      </div>
      <div class="m-field">
        <label for="s3-prefix">{$t('settings_sync_s3_prefix')}</label>
        <input id="s3-prefix" bind:value={cfg.s3.prefix} autocomplete="off" autocapitalize="off" />
      </div>
      <div class="m-field">
        <label for="s3-ak">{$t('settings_sync_s3_access_key')}</label>
        <input id="s3-ak" bind:value={cfg.s3.access_key} autocomplete="off" autocapitalize="off" />
      </div>
      <div class="m-field">
        <label for="s3-sk">{$t('settings_sync_s3_secret_key')}</label>
        <input id="s3-sk" type="password" bind:value={cfg.s3.secret_key} placeholder={cfg.s3.has_secret_key && cfg.s3.secret_key == null ? $t('secret_stored_placeholder') : ''} autocomplete="off" />
      </div>
      </div>
      <div class="m-list group">
        <button class="m-row" role="switch" aria-checked={cfg.s3.path_style} onclick={() => (cfg!.s3.path_style = !cfg!.s3.path_style)}>
          <span class="m-row-label">{$t('settings_sync_s3_path_style')}</span>
          <span class="toggle" class:on={cfg.s3.path_style}></span>
        </button>
      </div>
    {/if}

    <div class="m-list group fields">
    <div class="m-field">
      <label for="interval">{$t('settings_sync_interval')}</label>
      <select id="interval" bind:value={cfg.interval_sec}>
        {#each intervals as sec (sec)}
          <option value={sec}>{intervalLabel(sec)}</option>
        {/each}
      </select>
    </div>
    <div class="m-field">
      <label for="device">{$t('settings_sync_device_name')}</label>
      <input id="device" bind:value={cfg.device_name} autocomplete="off" />
    </div>
    </div>

    {#if syncsFiles}
    <div class="m-section">{$t('settings_sync_lf_section')}</div>
    <p class="m-hint">{$t('settings_sync_lf_hint')}</p>
    <div class="m-list group fields">
    <div class="two">
      <div class="m-field">
        <label for="lf-chunk">{$t('settings_sync_lf_chunk')}</label>
        <input id="lf-chunk" type="number" inputmode="numeric" min={LARGE_FILE_LIMITS.chunkMib[0]} max={LARGE_FILE_LIMITS.chunkMib[1]}
          value={cfg.large_files.chunk_mib}
          oninput={(e) => (cfg!.large_files.chunk_mib = clampNum((e.currentTarget as HTMLInputElement).value, LARGE_FILE_LIMITS.chunkMib))} />
      </div>
      <div class="m-field">
        <label for="lf-par">{$t('settings_sync_lf_parallelism')}</label>
        <input id="lf-par" type="number" inputmode="numeric" min={LARGE_FILE_LIMITS.parallelism[0]} max={LARGE_FILE_LIMITS.parallelism[1]}
          value={cfg.large_files.parallelism}
          oninput={(e) => (cfg!.large_files.parallelism = clampNum((e.currentTarget as HTMLInputElement).value, LARGE_FILE_LIMITS.parallelism))} />
      </div>
    </div>
    </div>
    <div class="m-list group">
      <button class="m-row" role="switch" aria-checked={cfg.large_files.resume} onclick={() => (cfg!.large_files.resume = !cfg!.large_files.resume)}>
        <span class="m-row-label">{$t('settings_sync_lf_resume')}</span>
        <span class="toggle" class:on={cfg.large_files.resume}></span>
      </button>
    </div>
    <p class="m-hint">{$t('settings_sync_lf_ram', { mib: String(largeFilePeakMib(cfg.large_files)) })}</p>
    {/if}

    {#each blocks as block (block.id)}
      <block.component bind:this={blockRefs[block.id]} />
    {/each}

    {#if !status.joined}
      <button class="btn btn-ghost wide action-btn" class:busy-anim={working === 'probe'} onclick={doProbe} disabled={busy}>
        <span class="action-icon" class:spin={working === 'probe'}><Icon name={working === 'probe' ? 'loader' : 'search'} size={16} /></span>
        {$t('settings_sync_probe')}
      </button>

      {#if probe}
        <!-- The passphrase of Veydan Cloud comes from the identity: the backend derives it. -->
        <p class="probe" class:danger={probe === 'foreign'}>{onCloud && probe !== 'foreign' ? $t('settings_sync_cloud_passphrase_hint') : $t(`settings_sync_probe_${probe}`)}</p>
        {#if probe !== 'foreign'}
          {#if !onCloud}
            <div class="m-field">
              <label for="pass">{$t('settings_sync_passphrase')}</label>
              <input id="pass" type="password" bind:value={passphrase} placeholder={$t('settings_sync_passphrase_placeholder')} autocomplete="off" />
            </div>
          {/if}
          {#if probe === 'empty'}
            <button class="btn btn-primary wide action-btn" class:busy-anim={working === 'create'} onclick={doCreate} disabled={busy || (!onCloud && passphrase.length < 8)}>
              <span class="action-icon" class:spin={working === 'create'}><Icon name={working === 'create' ? 'loader' : 'plus'} size={16} /></span>
              {$t('settings_sync_create')}
            </button>
          {:else}
            <button class="btn btn-primary wide action-btn" class:busy-anim={working === 'join'} onclick={doJoin} disabled={busy || (!onCloud && !passphrase)}>
              <span class="action-icon" class:spin={working === 'join'}><Icon name={working === 'join' ? 'loader' : 'lock'} size={16} /></span>
              {$t('settings_sync_join')}
            </button>
          {/if}
        {/if}
      {/if}
    {:else}
      <button
        class="btn wide action-btn"
        class:btn-primary={saveState !== 'saved'}
        class:btn-success={saveState === 'saved'}
        class:busy-anim={saveState === 'saving'}
        class:just-done={saveState === 'saved'}
        onclick={doSave}
        disabled={busy || saveState === 'saving'}
      >
        <span class="action-icon" class:spin={saveState === 'saving'}>
          <Icon
            name={saveState === 'saving' ? 'loader' : 'check'}
            size={16}
          />
        </span>
        {saveState === 'saving' ? $t('notes_saving') : saveState === 'saved' ? $t('common_saved') : $t('common_save')}
      </button>
    {/if}
  {/if}

  </div>
</div>

<style>
  .group { margin-bottom: var(--sp-4); }
  /* Fields in a card, as the rows of the lists. */
  .fields { padding: var(--sp-3) var(--sp-4) var(--sp-1); }
  .fields .m-field:last-child { margin-bottom: var(--sp-3); }
  /* A switch with its words in its row. */
  .switch { min-height: 64px; }
  .words { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .words .m-row-label { white-space: normal; }
  .sub { font-size: var(--fs-sm); line-height: 1.35; color: var(--text-2); }
  /* A tablet: one column of 560, as the sheets (mobile.css). */
  @media (min-width: 640px) { .m-body { width: 100%; max-width: 560px; margin: 0 auto; } }
  .m-body > :global(.settings-notices) { margin-top: var(--sp-3); }
  .device-card { flex-direction: column; align-items: stretch; gap: 2px; }
  .device-name { font-size: var(--fs-base); color: var(--text-1); }
  .device-own { font-size: var(--fs-xs); color: var(--text-3); }
  .device-id { font-size: var(--fs-sm); color: var(--text-2); word-break: break-all; }
  /* Words with their bar under them (base.css .seg); on a narrow phone a name that does not fit goes to the next line. */
  .backend { flex-wrap: wrap; max-width: 100%; }
  .two { display: grid; grid-template-columns: 1fr 1fr; gap: var(--sp-3); }
  .actions { display: flex; gap: var(--sp-2); }
  /* The two buttons share the card's width; a long word goes to the next line, not past the card. */
  .actions .btn { flex: 1 1 0; min-width: 0; padding-inline: var(--sp-2); white-space: normal; line-height: var(--lh-tight); height: auto; min-height: var(--touch, 44px); }
  .wide { width: 100%; margin-top: var(--sp-2); }
  .msg { font-size: var(--fs-sm); word-break: break-word; }
  .danger { color: var(--danger-text); }
  .warn { color: var(--warn-text); }
  .probe { font-size: var(--fs-sm); color: var(--text-2); margin: var(--sp-3) 0; }
  .prog { flex-direction: column; align-items: stretch; gap: 6px; padding-top: 10px; padding-bottom: 12px; }
  .bar { height: 6px; background: var(--surface-3); border-radius: var(--radius-pill); overflow: hidden; }
  .fill { height: 100%; background: var(--accent); border-radius: var(--radius-pill); transition: width 0.2s ease; }
  .prog-label { font-size: var(--fs-sm); color: var(--text-body); }
  .prog-detail { display: block; font-family: var(--font-mono); font-size: var(--fs-xs); color: var(--text-3); word-break: break-all; }
  .action-btn { justify-content: center; transition: background 0.25s ease, box-shadow 0.25s ease, transform 0.2s ease; }
  .action-btn.busy-anim { opacity: 1; }
  .action-btn.just-done { animation: action-pop 0.45s ease; }
  .action-icon { display: inline-flex; }
  @keyframes action-pop {
    0% { transform: scale(0.96); }
    40% { transform: scale(1.03); }
    100% { transform: scale(1); }
  }
</style>
