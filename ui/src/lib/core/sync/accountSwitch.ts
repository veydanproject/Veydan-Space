// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Another account on this device (platform-spec 9.9). A vault of Veydan Cloud
// is of one account: when another key signs, the next sync removes everything
// of the account before from this device — what never reached its vault too:
// nothing of it goes to the account of now —, leaves that vault and joins the
// vault of the account of now — by itself when it can, else the step of sync
// of a first start is shown, once for the switch. The removal of a key first
// lets the account sync what changed here (the messenger:
// identity/unsynced.ts). What would name the vault of the binding outside the
// device (the twelve words) waits while the switch runs (`SWITCHING`).

import type { AccountSwitch } from '$lib/core/api';

/** Mirrors `WORD_SWITCHING` in crates/sync-host/src/switch.rs (and `ACCOUNT_SWITCHING` of the escrow): the switch is under way. */
export const SWITCHING = 'sync_account_switching';
/** Where the switch whose step of sync was shown is kept, so it is shown once. */
export const SHOWN_KEY = 'sync_account_switch_shown';

/** Whether `e` — `{ code, message }` of a command, or a text — is the refusal `word`. */
export function isRefusal(e: unknown, word: string): boolean {
  if (typeof e === 'string') return e.startsWith(word);
  if (e == null || typeof e !== 'object') return false;
  const { code, message } = e as { code?: unknown; message?: unknown };
  return code === word || (typeof message === 'string' && message.startsWith(word));
}

/** What names one switch: the account and when it was made. */
export function switchId(sw: AccountSwitch): string {
  return `${sw.account}:${sw.at}`;
}

/** Whether the step of sync is to be shown for the switch: it waits for the person and was not shown for it yet. */
export function stepOwed(sw: AccountSwitch | null | undefined, shown: string | null): sw is AccountSwitch {
  return !!sw && typeof sw.step === 'string' && sw.step !== '' && shown !== switchId(sw);
}

/**
 * The device left the vault of the account before and joins the vault of the account of now by itself — no step waits
 * for the person, a storage that does not answer is asked again: the screens of sync say it connects by itself, not
 * only «Not connected» (QA 2026-12-10 round 3, W-2: an offline switch read as a device nobody would connect).
 */
export function joinsByItself(s: { joined: boolean; account_switch?: AccountSwitch | null } | null | undefined): boolean {
  return !!s && !s.joined && !!s.account_switch && !s.account_switch.step;
}

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/**
 * `call`, tried again while it is refused because the switch is under way:
 * the sync settles it by itself. After `tries` the last refusal is thrown.
 */
export async function whileSwitching<T>(call: () => Promise<T>, tries = 12, pause = 5000, wait: (ms: number) => Promise<void> = sleep): Promise<T> {
  for (let n = 1; ; n++) {
    try {
      return await call();
    } catch (e) {
      if (n >= tries || !isRefusal(e, SWITCHING)) throw e;
      await wait(pause);
    }
  }
}
