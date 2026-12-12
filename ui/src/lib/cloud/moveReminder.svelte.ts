// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The last step of the move to post-quantum protection (row 233 of §11 of internal/pq-plan.md): a vault of Veydan Cloud
// made before 5.3.0 is only wrapped again by the update, and its data stays under the old key until the person
// re-encrypts it, by their word alone (cloud-recovery.md 14.8, decision Р2). The card of the vault on the page of the
// account said so, and almost nobody opens that page: the settings say it at their top (`ModuleDef.settingsNotice`),
// with a dot on «Настройки» while it stands, only where this device can do something, never while a re-encryption runs,
// and they say whether the other devices are updated: one that is not stops syncing at a re-encryption until it is
// updated and confirmed.

import type { StorageDevice } from '$lib/core/api';
import { deviceRows } from '$lib/core/sync/devices';
import { VAULT_EVENT, cloudApi, type CloudVaultStatus } from '$lib/cloud/api';
import { startChecks, trustedStep, whyKey } from '$lib/cloud/vaultWords';

/** The version since which an app follows a re-encryption of the vault: the one of the post-quantum protection. */
export const MOVE_SINCE: readonly [number, number, number] = [5, 3, 0];

/** The card of the vault, its tab opened and the confirmation of a re-encryption asked at once (`VaultCard` `askStart`). */
export const MOVE_HREF = '/cloud?section=sync-vault&start=1';
/** The card of the 12 words, where new ones are issued (as the remedy of the card of the vault leads). */
export const WORDS_HREF = '/cloud?section=recovery-key';

/**
 * What the reminder offers: the re-encryption (`recreate`), new words first (`words`, row 230), the line that they
 * are issued on the device that keeps the 12 words (`words_elsewhere`; a button only where words issued here let this
 * device re-encrypt the vault, `reissue_here`, №13 of the review of 2026-12-12), or the four steps for trusted people
 * set up on this device, in place of the first two (`steps`, №12 of that review).
 */
export type ReminderWay = 'recreate' | 'words' | 'words_elsewhere' | 'steps';

/** A re-encryption runs here or on another device, or a start here reads the vault (`move`, 14.6). */
export function moveBusy(s: CloudVaultStatus): boolean {
  if (startChecks(s)) return true;
  const m = s.move;
  if (!m) return false;
  if (m.stage === 'none') return m.elsewhere;
  return m.stage !== 'ended' && m.stage !== 'deleted';
}

/**
 * Whether the settings remind of the re-encryption, and with what: only of a vault of Veydan Cloud made before 5.3.0
 * (the warnings `vault_v1`, `vault_rewrapped`: `whyKey`), only where the remedy is one this device acts on or names
 * (`recreate`, `reissue_words`, `reissue_words_elsewhere`; `confirm_device` or none says nothing), and never while a
 * re-encryption runs here or elsewhere. While the four steps of the trusted people stand (`trusted_step`), they are
 * said in place of the first two. The last step, adding the people again, is said on the card of the vault only: the
 * vault is closed by then, and the settings do not call for a choice the person may have made. Null otherwise.
 */
export function reminderOf(s: CloudVaultStatus | null | undefined): ReminderWay | null {
  if (!s || s.storage !== 'cloud' || s.why_not || !whyKey(s) || moveBusy(s)) return null;
  switch (s.remedy) {
    case 'recreate':
      return trustedStep(s) === 3 ? 'steps' : 'recreate';
    case 'reissue_words':
      return trustedStep(s) ? 'steps' : 'words';
    case 'reissue_words_elsewhere':
      return 'words_elsewhere';
    default:
      return null;
  }
}

/** The version a build names («Veydan Space 5.3.0», «space 5.3.0-rc.2»): its last word; null when it names none. */
export function versionOf(build: string | null | undefined): [number, number, number] | null {
  const m = /(\d+)\.(\d+)\.(\d+)\S*$/.exec((build ?? '').trim());
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

/** A build of 5.3.0 or later (an rc of 5.3.0 too); none, or one that names no version, is not. */
export function followsMove(build: string | null | undefined): boolean {
  const v = versionOf(build);
  if (!v) return false;
  for (let i = 0; i < 3; i++) if (v[i] !== MOVE_SINCE[i]) return v[i] > MOVE_SINCE[i];
  return true;
}

/** Whether the other devices are updated: all of them, or these are not; null while the list holds no device. */
export type DevicesState = { all: true } | { all: false; behind: StorageDevice[] } | null;

/**
 * The devices of the vault by their cards (`storage_devices` of the status of sync): this one runs this app; another
 * whose card is absent or names an older version is not updated. What the list hides is no device: a device the
 * person removed (and silent since), the earlier records of this one, the data a re-encryption carried. Null while the
 * list has no device at all (not read yet): nothing is said of them then.
 */
export function devicesState(list: StorageDevice[] | null | undefined): DevicesState {
  const rows = deviceRows(list).filter((r) => r.kind === 'device');
  if (rows.length === 0) return null;
  const behind = rows.filter((r) => !r.device.own && !followsMove(r.device.build)).map((r) => r.device);
  return behind.length ? { all: false, behind } : { all: true };
}

class MoveReminder {
  /**
   * The status of the vault as last known here: told by the module as a look of its own ends (`cloud://vault`: at the
   * start, every hour, after a cycle that moved the device, while a course goes on), or read by the card of the vault.
   */
  status = $state.raw<CloudVaultStatus | null>(null);

  /** What the settings say now; null: nothing. */
  get way(): ReminderWay | null {
    return reminderOf(this.status);
  }

  /** The status the card of the vault or a look just gave. */
  note(s: CloudVaultStatus | null | undefined): void {
    if (s) this.status = s;
  }
}

export const moveReminder = new MoveReminder();

let unlisten: (() => void) | null = null;
let listening = false;
let asked = false;

/** Part of `ModuleDef.start`: the statuses the module tells are kept; idempotent. */
export async function listenMoveReminder(): Promise<void> {
  if (listening || typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
  listening = true;
  const { listen } = await import('@tauri-apps/api/event');
  const un = await listen<CloudVaultStatus | null>(VAULT_EVENT, (e) => moveReminder.note(e.payload));
  if (listening) unlisten = un;
  else un();
}

/** Part of `ModuleDef.stop`: nothing is kept of a module that is off. */
export function stopMoveReminder(): void {
  listening = false;
  unlisten?.();
  unlisten = null;
  moveReminder.status = null;
  asked = false;
}

/**
 * The settings are shown and nothing was told since the app started (a window opened again over a running app): the
 * look of the vault, once in a run — it is the one the person asks for (`cloud_vault_status`), never made by itself.
 */
export async function readMoveReminderOnce(): Promise<void> {
  if (moveReminder.status || asked) return;
  asked = true;
  try {
    moveReminder.note(await cloudApi.vaultStatus());
  } catch {
    // A product or a host without the vault: nothing to remind of.
  }
}
