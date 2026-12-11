// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The call wrapper and the commands of the shell (lock, sync, settings, system,
// demo, start, the switches of the modules). A module's commands live in its own `api.ts`, which
// spreads this object and adds its groups (platform-spec 11.5), so call sites
// read `api.<group>.<command>` wherever they are.

import type { LockStatus, LockSecret, LockSetResult, HostInfo, UpdateCheck, UpdateRequired } from '$lib/core/types';

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Label of the current Tauri window ('main' in the browser/dev mock). */
export function windowLabel(): string {
  if (typeof window === 'undefined') return 'main';
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__?: { metadata?: { currentWindow?: { label?: string } } };
    }
  ).__TAURI_INTERNALS__;
  return internals?.metadata?.currentWindow?.label ?? 'main';
}

/** True in a window of a module's own (`ModuleDef.windows`): theme + chrome only. */
export function isSecondaryWindow(): boolean {
  return windowLabel() !== 'main';
}

/** A reference to an entity of any module: the two halves of a tag `kind:id`. */
export interface LabelRef {
  kind: string;
  id: string;
}

/**
 * The answer of `labels_resolve` for one reference; `name` is null while the
 * catalog of names has none. `color` is the label's color (a workspace's)
 * when it is a hex color `#rgb` / `#rrggbb`, else null.
 */
export interface LabelName extends LabelRef {
  name: string | null;
  color: string | null;
}

/**
 * The names the plain browser's `labels_resolve` knows: the entities of
 * Space a demo entry of another module links to. Any other reference has no
 * name and is shown by its kind and short id.
 */
const devLabels: Record<string, { name: string; color?: string }> = {
  'workspace:demo-ws-smm': { name: 'SMM', color: '#22c55e' },
  'profile:demo-pr-brand-a': { name: 'Brand A' },
  'note:demo-note-deploy': { name: 'Deploy' },
};

/**
 * Answers of `call` in a plain browser (`vite dev` without Tauri); modules
 * add theirs. A function is called with the arguments of the command.
 */
const devMocks: Record<string, unknown> = {
  update_supported: true,
  updater_check: null,
  update_required: { level: 'none', current: '0.0.0', below: null, can_open: false, serial: null, held: false, held_since: null },
  update_required_check: { level: 'none', current: '0.0.0', below: null, can_open: false, serial: null, held: false, held_since: null },
  update_required_shown: null,
  update_required_busy: null,
  app_start_error: null,
  // A plain browser has no share sheet of the system: nothing was shared (`core/shares`). The fallback of an
  // unknown command, an empty list, would pass for a share without its files.
  shares_take: null,
  lock_status: { enabled: false, locked: false, timeout_min: 5, vault: 'none', kind: 'password', hint: null, has_recovery: false, recovery_version: null, recovery_held: false, secrets_unread: false, unsupported: false, reset_carries: false, give_up_boxes: [], asks_recovery: false },
  labels_resolve: (args?: Record<string, unknown>): LabelName[] =>
    ((args?.items ?? []) as LabelRef[]).map(({ kind, id }) => {
      const label = devLabels[`${kind}:${id}`];
      return { kind, id, name: label?.name ?? null, color: label?.color ?? null };
    }),
};

/** A module's answer for a command in the plain browser. */
export function mockCommand(cmd: string, value: unknown): void {
  devMocks[cmd] = value;
}

export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauri) {
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<T>(cmd, args);
  }
  console.warn(`[dev-browser] invoke('${cmd}')`, args ?? '');
  const mock = cmd in devMocks ? devMocks[cmd] : [];
  return (typeof mock === 'function' ? mock(args) : mock) as T;
}

export const api = {
  /** The lock of the app and the vault key; the shell owns these commands. */
  lock: {
    status: () => call<LockStatus>('lock_status'),
    set: (secret: LockSecret | null, current?: string) =>
      call<LockSetResult>('lock_set', {
        password: secret?.password ?? null,
        kind: secret?.kind ?? null,
        hint: secret?.hint ?? null,
        current: current ?? null,
      }),
    recoveryRegenerate: (current: string) => call<string>('lock_recovery_regenerate', { current }),
    recoveryCheck: (code: string) => call<void>('lock_recovery_check', { code }),
    recover: (code: string, secret: LockSecret) =>
      call<LockSetResult>('lock_recover', { code, ...secret }),
    /** A lock whose recovery wrap is the Recovery Key of 12 words: the words stay valid. */
    recoverKeep: (words: string, secret: LockSecret) =>
      call<LockStatus>('lock_recover_keep', { words, ...secret }),
    timeoutSet: (minutes: number) => call<LockStatus>('lock_timeout_set', { minutes }),
    unlock: (password: string) => call<LockStatus>('lock_unlock', { password }),
    lock: () => call<LockStatus>('lock_lock'),
    touch: () => call<void>('lock_touch'),
    /** How many keys the vault replaced are still closed: what this device kept under them waits for their secret. */
    replacedKeys: () => call<number>('vault_replaced_keys'),
    /** The PIN or password this device had before, or the recovery key (12 words or the code): how many keys stay closed. */
    replacedKeysOpen: (secret: string) => call<number>('vault_replaced_keys_open', { secret }),
    /**
     * Gives up what waits for a secret nobody has (`confirm` is the word `DELETE`). `secret`: the PIN or password of
     * the lock, where there is one. `recoveryUnused`: the person says the recovery key is not to be had.
     */
    giveUp: (confirm: string, secret: string | null, recoveryUnused: boolean) =>
      call<LockStatus>('vault_replaced_keys_give_up', { confirm, secret, recoveryUnused }),
  },

  media: {
    /** Lets the webview answer camera / microphone requests before `getUserMedia`. */
    grantAccess: () => call<void>('media_grant_access'),
  },

  system: {
    openUrl: (url: string) => call<void>('open_url', { url }),
    /** OS clipboard via the backend; works outside a user-gesture context */
    clipboardWriteText: (text: string) => call<void>('clipboard_write_text', { text }),
    updateSupported: () => call<boolean>('update_supported'),
    hostInfo: () => call<HostInfo>('host_info'),
  },

  /** The catalog of names (platform-spec 10.2): what an entity of any module is called. */
  labels: {
    /**
     * One answer per reference, in their order: the owner's name where the
     * product has the module, the synced label where it has not, null where
     * there is none. Names only; nothing is written.
     */
    resolve: (items: LabelRef[]) => call<LabelName[]>('labels_resolve', { items }),
  },

  /** The check for a new version where there is no updater (a phone). */
  update: {
    /** `manual: false` is the check of the start: once a day, not on a metered network, silent. */
    check: (manual: boolean) => call<UpdateCheck>('update_check', { manual }),
    /** Opens the release page of the version the last check found. */
    open: () => call<void>('update_open'),
    /** What the network asks of this build, from the signed manifest (on every platform, from a store too). */
    required: () => call<UpdateRequired>('update_required'),
    /** Opens where the update is: the manifest's address, the store's page or the release page. */
    requiredOpen: () => call<void>('update_required_open'),
    /** «Check again»: the shell asks the project's places now, then answers as `required`. */
    requiredCheck: () => call<UpdateRequired>('update_required_check'),
    /** What the page shows: `app`, or `update` (the screen of a block, in place of the app). */
    requiredShown: (screen: 'app' | 'update') => call<void>('update_required_shown', { screen }),
    /** What this window is in the middle of: a held block waits for every window. */
    requiredBusy: (inCall: boolean, editor: boolean) =>
      call<void>('update_required_busy', { call: inCall, editor }),
  },

  /**
   * The updater of a computer (14.3): only a version newer than this build. The modules
   * stop before the installer of Windows takes over and before the restart.
   */
  updater: {
    /** The version an update offers, or null when this build is the newest. */
    check: () => call<string | null>('updater_check'),
    /** Downloads and installs; on Windows the app exits into the installer. */
    install: async (onprogress: (event: UpdaterProgress) => void): Promise<void> => {
      if (isTauri) {
        const { Channel, invoke } = await import('@tauri-apps/api/core');
        const channel = new Channel<UpdaterProgress>();
        channel.onmessage = onprogress;
        return invoke<void>('updater_install', { onProgress: channel });
      }
      return call<void>('updater_install');
    },
    /** Starts the app again on the files the update put in place. */
    relaunch: () => call<void>('app_relaunch'),
  },

  sync: {
    getConfig: () => call<SyncConfig>('sync_get_config'),
    setConfig: (cfg: SyncConfig) => call<void>('sync_set_config', { cfg }),
    probe: () => call<'empty' | 'vault' | 'foreign'>('sync_probe'),
    createVault: (passphrase: string) => call<SyncStatus>('sync_create_vault', { passphrase }),
    /**
     * `acceptV1`: the person's word to join a vault of Veydan Cloud refused with `vault_downgraded`, the
     * sha256 of the manifest they were shown (`refused_manifest` of the status), in hex.
     */
    joinVault: (passphrase: string, acceptV1: string | null = null) =>
      call<SyncStatus>('sync_join_vault', acceptV1 ? { passphrase, acceptV1 } : { passphrase }),
    leave: () => call<SyncStatus>('sync_leave'),
    /**
     * A joined device is pointed at the storage of `cfg`, not saved yet. `same`: its own vault at
     * another address, the config is saved. `foreign`: nothing changed. `empty`, `vault`: the device
     * left its vault and the config is saved; a create or a join there is next.
     */
    changeStorage: (cfg: SyncConfig) => call<'same' | 'foreign' | 'empty' | 'vault'>('sync_change_storage', { cfg }),
    changePassphrase: (old: string, newPassphrase: string) =>
      call<void>('sync_change_passphrase', { old, new: newPassphrase }),
    /** `freshDevices`: only the screen of the device list asks, once on open; it makes the host read the cards anew. */
    status: (freshDevices?: boolean) => (freshDevices ? call<SyncStatus>('sync_status', { freshDevices: true }) : call<SyncStatus>('sync_status')),
    /** Remove a device from the list (D31): nothing is deleted in the vault. Refused with a word of `deviceForgetKey`. */
    deviceForget: (id: string, confirm: boolean) => call<SyncStatus>('sync_device_forget', { id, confirm }),
    runNow: () => call<SyncStatus>('sync_run_now'),
    /** Background cycle if a vault is joined and the rate limit allows. */
    trigger: () => call<void>('sync_trigger'),
    debugGet: () => call<SyncDebugState>('sync_debug_get'),
    debugSet: (enabled: boolean) => call<void>('sync_debug_set', { enabled }),
    debugClear: () => call<void>('sync_debug_clear'),
  },

  settings: {
    getTray: () => call<TraySettings>('tray_settings_get'),
    setTray: (s: TraySettings) =>
      call<void>('tray_settings_set', {
        minimizeToTray: s.minimize_to_tray,
        closeToTray: s.close_to_tray,
        startHidden: s.start_hidden,
      }),
    setTrayLabels: (labels: TrayLabels) => call<void>('tray_set_labels', { labels }),
    setLocale: (locale: string) => call<void>('app_locale_set', { locale }),
    getLocale: () => call<string | null>('app_locale_get'),
    windowMinimize: () => call<void>('window_minimize'),
  },

  demo: {
    /** `secret`: the lock's, when one is set. Refused by a release built without the demo data (`HostInfo.demo`). */
    seed: (locale: 'ru' | 'en', secret: string | null) => call<void>('demo_seed', { locale, secret }),
  },

  app: {
    /** Non-null in a degraded start: no other command works until the cause is fixed. */
    startError: () => call<StartError | null>('app_start_error'),
    /**
     * `secret`: the lock's, when one is set. `device`: a device joined to a vault leaves it first and
     * the other devices keep their data; `all`: the deletion goes to every device of the vault.
     */
    clearData: (secret: string | null, scope: 'device' | 'all') => call<void>('app_clear_data', { secret, scope }),
  },

  /** Which modules this device keeps on (platform-spec 12); the shell owns these. */
  modules: {
    list: () => call<ModulesView>('modules_list'),
    /** Refused with `modules_last` for the last module that is on. */
    setEnabled: (id: string, enabled: boolean) => call<ModulesView>('modules_set_enabled', { id, enabled }),
    /** The answer to the first start's question: the modules to keep on. */
    choose: (enabled: string[]) => call<ModulesView>('modules_choose', { enabled }),
    /** The first start is over where there was no choice of modules to make. */
    firstRunDone: () => call<ModulesView>('modules_first_run_done'),
  },
};

/** Emitted with `ModulesView` whenever the modules that are on change. */
export const MODULES_CHANGED_EVENT = 'modules://changed';

/** A module with a switch of its own and whether it is on. */
export interface ModuleState {
  id: string;
  enabled: boolean;
}

export interface ModulesView {
  /** In the order of the product. */
  modules: ModuleState[];
  /** A new data file: the user has not said yet which modules to use. */
  first_run: boolean;
}

export interface TraySettings {
  minimize_to_tray: boolean;
  close_to_tray: boolean;
  start_hidden: boolean;
}

/**
 * Why the app started without its data. `db_foreign`: the file at `path` is not a Veydan 5
 * database. `db_dev_schema`: it is one, with the schema of another build. `db_failed`: the
 * file or its folder at `path` could not be read, created or opened; `reason` says why.
 */
export interface StartError {
  code: 'db_foreign' | 'db_dev_schema' | 'db_failed';
  /** Absolute path of the file (or, for `db_failed`, of the folder) the start stopped at */
  path: string;
  /** `db_failed`: the error as the system gave it */
  reason?: string;
}

/** What `updater_install` tells while the update downloads. */
export type UpdaterProgress =
  | { event: 'chunk'; len: number; total: number | null }
  | { event: 'downloaded' };

export interface SyncConfig {
  enabled: boolean;
  backend: 'folder' | 's3' | 'webdav' | string;
  folder_path: string;
  s3: {
    endpoint: string;
    region: string;
    bucket: string;
    prefix: string;
    access_key: string;
    /** Not returned by the backend. On save: null/undefined = keep stored, '' = clear. */
    secret_key?: string | null;
    has_secret_key: boolean;
    path_style: boolean;
  };
  webdav: {
    url: string;
    username: string;
    /** Same three-state rule as `s3.secret_key`. */
    password?: string | null;
    has_password: boolean;
  };
  interval_sec: number;
  /** Replicate firefox-profile directories, not only metadata. */
  profile_files: boolean;
  device_name: string;
  /** Device-local chunked transfer settings; new files only. */
  large_files: LargeFileSettings;
}

export interface LargeFileSettings {
  /** 1..64 */
  chunk_mib: number;
  /** 1..8 */
  parallelism: number;
  resume: boolean;
}

export const LARGE_FILE_LIMITS = { chunkMib: [1, 64], parallelism: [1, 8] } as const;

/** Rough peak RAM of a transfer: one buffer per in-flight chunk plus crypto copies. */
export function largeFilePeakMib(s: LargeFileSettings): number {
  return s.chunk_mib * (s.parallelism + 1) * 2;
}

export interface SyncLease {
  profile_id: string;
  device_id: string;
  device_name: string;
  own: boolean;
}

export interface SyncProgress {
  phase: string;
  percent: number;
  current: number;
  total: number;
  detail: string;
}

/** Whether a device holds the protection key of the account, by its card (platform-spec 9.8). */
export type DeviceKey = 'confirmed' | 'unconfirmed' | 'unknown';

export interface StorageDevice {
  id: string;
  name: string;
  own: boolean;
  /** An older build of the host sends none of the fields below. */
  key?: DeviceKey;
  generation?: number | null;
  /** When its card was written, seconds of that device's own clock. */
  card_at?: number | null;
  /** Its last write, seconds of the server (Veydan Cloud only). */
  last_write_at?: number | null;
  /** An id this install wrote under before. */
  former_own?: boolean;
  /** The log a re-creation made up for devices that did not come back: no device stands behind it. */
  carried?: boolean;
  /** A device forgot it and it has not written since. */
  forgotten?: boolean;
  /** The product and its version its card names («Veydan Space 5.3.0»); none without a card or from a card without it. */
  build?: string | null;
}

export interface SyncDebugEntry {
  seq: number;
  at: string;
  cycle: number;
  source: string;
  level: string;
  step: string;
  message: string;
}

export interface SyncDebugState {
  enabled: boolean;
  entries: SyncDebugEntry[];
}

export interface SyncStatus {
  enabled: boolean;
  joined: boolean;
  running: boolean;
  vault_id: string | null;
  device_id: string;
  peers: number;
  last_run: string | null;
  last_error: string | null;
  last_warning: string | null;
  conflicts: { note_id: string; title: string }[];
  /** Profiles whose files changed on both sides; `note_id` holds the profile id. */
  profile_conflicts: { note_id: string; title: string }[];
  profile_leases: SyncLease[];
  /** Remote ops received in the last cycle. */
  last_applied: number | null;
  /** Filled by the background sync cycle. */
  storage_devices: StorageDevice[];
  gc_last: string | null;
  blobs_total: number | null;
  blobs_removed_last_gc: number | null;
  /** Chunked large-file objects (manifests + chunks) after the last cleanup. */
  lf_total: number | null;
  lf_removed_last_gc: number | null;
  /** The device joined and has not read the vault in full yet: it sends nothing until then. */
  first_read_pending: boolean;
  /** Another account signs on this device: the vault of the account before was left and the one of now is joined (platform-spec 9.9). */
  account_switch?: AccountSwitch | null;
}

/** The switch of the sync of this device to the vault of another account (`sync_status`). */
export interface AccountSwitch {
  /** The account of now, hex. */
  account: string;
  /** When the switch was made, ms. */
  at: number;
  /** What went from this device (the vault before holds it) and what stayed (changed or made here since). */
  forgot: { removed: number; kept: number };
  /** Null while the device joins by itself; the word of why it does not (`no_vault`, `no_account`, …): the step of sync of a first start is shown. */
  step: string | null;
  /** The last try, ms. */
  tried: number;
}

/**
 * The tray menu's words in the active locale, by key: the shell's own (`show`,
 * `hide`, `quit`, `tooltip`) and those of the modules (`ModuleDef.tray`). A
 * key nobody sends keeps its English default in the backend.
 */
export type TrayLabels = Record<string, string>;
