// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The update the network asks for (internal/platform-spec.md 14.8): the shell
// reads it from the project's signed manifest (`update_required`) and tells
// the page when it changes (`update-required`). A `block` the shell does not
// hold puts the screen of the update in place of the app (the root layout); a
// held one — learned while the app is on the screen — shows a banner that
// cannot be closed until the shell applies it at a safe moment (every window
// hidden or the app in the background for ten minutes with no call and no
// editor busy in any window, or a day after the hold began — never during a
// call). The shell decides it, as it keeps every later answer the block until
// it is lifted; the page tells it what it shows (`update_required_shown`) and
// what this window is in the middle of (`update_required_busy`). `warn` shows
// the banner that may be closed, until the next start or until the manifest
// asks for another version.

import { api } from '$lib/core/api';
import { isBusy, type BusyKind } from '$lib/core/ui/busy';
import { formatError } from '$lib/core/utils';
import type { UpdateRequired } from '$lib/core/types';
import type { DataSave } from '$lib/core/module';

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** The event of the shell (`veydan_shell::required::EVENT`). */
export const UPDATE_REQUIRED_EVENT = 'update-required';

/** The waits between the asks of a start the shell did not answer (ms). */
const ASK_AGAIN_MS = [250, 1000, 4000];
/** After them, how often it is asked until it answers (ms). */
const ASK_LATER_MS = 30_000;
/** How often the window tells the shell what it is in the middle of, when that changed (ms). */
export const BUSY_TICK_MS = 10_000;

/** What the page shows, for the shell (`update_required_shown`). */
export type ShownScreen = 'app' | 'update';

export interface UpdateRequiredDeps {
  ask: () => Promise<UpdateRequired>;
  /** Calls `take` with every answer the shell tells; resolves to the unsubscribe. */
  subscribe: (take: (answer: UpdateRequired) => void) => Promise<() => void>;
  open: () => Promise<void>;
  /** «Check again»: the shell asks the network now and answers. */
  check: () => Promise<UpdateRequired>;
  wait: (ms: number) => Promise<void>;
  /** Tells the shell what the page shows. */
  shown: (screen: ShownScreen) => Promise<void>;
  /** A module says the person is in a call or an editor (core/ui/busy). */
  busy: (kind: BusyKind) => boolean;
  /** Tells the shell what this window is in the middle of. */
  tellBusy: (call: boolean, editor: boolean) => Promise<void>;
}

const tauriDeps: UpdateRequiredDeps = {
  ask: () => api.update.required(),
  subscribe: async (take) => {
    if (!isTauri) return () => {};
    const { listen } = await import('@tauri-apps/api/event');
    return listen<UpdateRequired>(UPDATE_REQUIRED_EVENT, (e) => take(e.payload));
  },
  open: () => api.update.requiredOpen(),
  check: () => api.update.requiredCheck(),
  wait: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  shown: (screen) => api.update.requiredShown(screen),
  busy: isBusy,
  tellBusy: (call, editor) => api.update.requiredBusy(call, editor),
};

export class UpdateRequiredStore {
  answer = $state<UpdateRequired | null>(null);
  /** The `below` of the banner the person closed in this run. */
  closed = $state<string | null>(null);
  error = $state('');
  /** «Check again» is asking. */
  checking = $state(false);
  /** Nothing of the app but the screen of the update: a block the shell does not hold. */
  readonly blocked = $derived(this.answer?.level === 'block' && !this.answer.held);
  /** A block that waits for a safe moment: the banner with its words, which cannot be closed. */
  readonly heldBlock = $derived(this.answer?.level === 'block' && !!this.answer.held);
  /** The banner: a held block, or a warning not closed for the same version. */
  readonly warned = $derived(
    this.heldBlock || (this.answer?.level === 'warn' && this.closed !== this.answer?.below),
  );

  private readonly deps: UpdateRequiredDeps;
  private listening = false;
  /** What the shell was told the page shows, or is being told. */
  private said: ShownScreen | null = null;
  /** What the shell was told this window is in the middle of. */
  private busySaid: string | null = null;
  private watching = false;

  constructor(deps: UpdateRequiredDeps = tauriDeps) {
    this.deps = deps;
  }

  take(answer: UpdateRequired) {
    this.answer = answer;
  }

  /** The app is on the screen of this page: from now on the shell holds a block for a safe moment. */
  markShown() {
    this.say('app');
  }

  /** The screen of the update is in place of the app: the shell keeps it until the block is lifted. */
  markScreen() {
    this.say('update');
  }

  /** Told once per change, and again until the shell hears it — while the page still shows it. */
  private say(screen: ShownScreen) {
    if (this.said === screen) return;
    this.said = screen;
    void this.sayUntilHeard(screen);
  }

  private async sayUntilHeard(screen: ShownScreen) {
    for (let i = 0; this.said === screen; i++) {
      try {
        await this.deps.shown(screen);
        return;
      } catch (e) {
        console.error('update_required_shown failed', e);
      }
      await this.deps.wait(ASK_AGAIN_MS[i] ?? ASK_LATER_MS);
    }
  }

  /** Tells the shell what this window is in the middle of, when it changed or was not heard. */
  reportBusy() {
    const call = this.deps.busy('call');
    const editor = this.deps.busy('editor');
    const now = `${call}/${editor}`;
    if (this.busySaid === now) return;
    this.busySaid = now;
    this.deps.tellBusy(call, editor).catch((e) => {
      if (this.busySaid === now) this.busySaid = null;
      console.error('update_required_busy failed', e);
    });
  }

  /**
   * Hear the shell, then ask for the answer of now: subscribed first, so an
   * answer told in between is not lost. A shell that refuses is asked again
   * — a few times before the page goes on, then in the background until it
   * answers — never taken for "nothing asked".
   */
  async start() {
    await this.listen();
    await this.load();
  }

  /** The answer of now; asked again while the shell does not answer. */
  async load() {
    for (const ms of [...ASK_AGAIN_MS, null]) {
      try {
        this.take(await this.deps.ask());
        return;
      } catch (e) {
        console.error('update_required failed', e);
      }
      if (ms !== null) await this.deps.wait(ms);
    }
    void this.askUntilAnswered();
  }

  private async askUntilAnswered() {
    for (;;) {
      await this.deps.wait(ASK_LATER_MS);
      try {
        this.take(await this.deps.ask());
        return;
      } catch (e) {
        console.error('update_required failed', e);
      }
    }
  }

  /** Follows what the shell tells, once per run. */
  async listen() {
    if (this.listening) return;
    this.listening = true;
    try {
      await this.deps.subscribe((answer) => this.take(answer));
    } catch (e) {
      this.listening = false;
      console.error('the event of the update is not heard', e);
    }
  }

  /** Tells the shell what this window is in the middle of, now, every BUSY_TICK_MS and as it is hidden. Once a run. */
  watch() {
    if (this.watching || typeof document === 'undefined') return;
    this.watching = true;
    this.reportBusy();
    document.addEventListener('visibilitychange', () => this.reportBusy());
    setInterval(() => this.reportBusy(), BUSY_TICK_MS);
  }

  /** The banner of a warning goes until the next start, or until another version is asked for; that of a held block stays. */
  close() {
    this.closed = this.answer?.below ?? null;
  }

  /** «Check again»: a block lifted by the network lets the app in. */
  async check() {
    if (this.checking) return;
    this.checking = true;
    this.error = '';
    try {
      this.take(await this.deps.check());
    } catch (e) {
      this.error = formatError(e);
      console.error('update_required_check failed:', this.error);
    } finally {
      this.checking = false;
    }
  }

  /** Where the update is: the manifest's address, the store's page or the release page. */
  async open() {
    this.error = '';
    try {
      await this.deps.open();
    } catch (e) {
      this.error = formatError(e);
      console.error('update_required_open failed:', this.error);
    }
  }
}

export const updateRequired = new UpdateRequiredStore();

/** How the screen of a block saves the data (UpdateRequiredExport). */
export interface ExportPlan {
  save: DataSave;
  /** The notes alone, where the product keeps more (passwords, chats): the screen says so. */
  notesOnly: boolean;
}

/**
 * The save the product already has, on this device's data alone: the first
 * of the saves its modules give (`ModuleDef.dataSave`, by their order) that
 * is ready — the full encrypted backup of the data folder where it is set up
 * (Space), else the export of the notes (Space, Notes); on a computer only —
 * both are commands of one. Pass, Chat and a phone have none: null, and the
 * screen says the data stays on the device. No export of passwords. The core
 * names no command of a module here (platform-spec 17.1): each save is the
 * module's own.
 */
export async function exportWay(o: {
  desktop: boolean;
  /** The saves of the product's modules (`registry.dataSaves()`). */
  saves: readonly DataSave[];
  has: (module: string) => boolean;
}): Promise<ExportPlan | null> {
  if (!o.desktop) return null;
  for (const save of [...o.saves].sort((a, b) => a.order - b.order)) {
    try {
      if (save.ready && !(await save.ready())) continue;
    } catch (e) {
      console.error('a save of the data cannot tell whether it is ready', e);
      continue;
    }
    return { save, notesOnly: !!save.part && (o.has('pass') || o.has('messenger')) };
  }
  return null;
}

/**
 * The button of the update: on a computer whose updater can do it, the update
 * itself (the updater store shows the progress); otherwise, and when the
 * updater has none to offer, the place the shell knows.
 */
export async function startUpdate(desktop: boolean): Promise<void> {
  if (desktop) {
    const { updaterStore } = await import('$lib/core/store/updater.svelte');
    await updaterStore.init();
    if (updaterStore.supported) {
      await updaterStore.check();
      if (updaterStore.status === 'available') {
        await updaterStore.install();
        return;
      }
    }
  }
  await updateRequired.open();
}
