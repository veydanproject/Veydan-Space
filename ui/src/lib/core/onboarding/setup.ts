// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What is left to set up after the first start: the core's own (sync) and
// what the modules add (the account, the recovery words), in one order. The
// card «Finish setting up» lists all of it. The lock of the app is not
// among them: whether to set one is the person's own business, and its
// place is the settings.

import { api } from '$lib/core/api';
import type { SetupItem } from '$lib/core/module';
import { isMobile } from '$lib/core/platform';
import { registry } from '$lib/core/registry';
import { vaultWord } from '$lib/core/sync/cloud';

/** The settings of sync: a page on a phone, a card of the settings on a computer. */
export const SYNC_HREF = isMobile ? '/settings/sync' : '/settings#sync';

/** Mirrors `words::NEEDS_CONFIRM` in crates/cloud/src/vault.rs: the vault of the account waits for this device to be confirmed. */
export const VAULT_NEEDS_CONFIRM = 'vault_needs_confirm';

/**
 * Whether a join was refused because this device is to be confirmed first (a sign-in with the key alone): the
 * step of sync then leads to the confirmation, not to the same button again (QA 2026-12-10, F8). The word comes
 * as the code of the module's error, or inside the text of the core's (`other` with `vault_needs_confirm: …`).
 */
export function joinNeedsConfirm(e: unknown): boolean {
  if (vaultWord(e)?.code === VAULT_NEEDS_CONFIRM) return true;
  if (e == null || typeof e !== 'object') return typeof e === 'string' && e.includes(`${VAULT_NEEDS_CONFIRM}:`);
  const { code, message } = e as { code?: unknown; message?: unknown };
  return code === VAULT_NEEDS_CONFIRM || (typeof message === 'string' && message.includes(`${VAULT_NEEDS_CONFIRM}:`));
}

const coreItems: SetupItem[] = [
  {
    id: 'sync',
    order: 20,
    title: 'setup_sync',
    icon: 'refresh-cw',
    href: () => SYNC_HREF,
    step: 'sync',
    done: async () => (await api.sync.status()).joined,
  },
];

/** A line of the list with what is known of it now. */
export interface SetupLine {
  item: SetupItem;
  done: boolean;
}

/** Everything there is to set up in this product, in its order. */
export function setupItems(): SetupItem[] {
  return [...coreItems, ...registry.setup()].sort((a, b) => a.order - b.order);
}

/** The lines to show, each with whether it is done; one that cannot be asked counts as not done. */
export async function setupLines(items: SetupItem[] = setupItems()): Promise<SetupLine[]> {
  const lines = await Promise.all(
    items.map(async (item) => {
      try {
        if (item.visible && !(await item.visible())) return null;
        return { item, done: await item.done() };
      } catch {
        return { item, done: false };
      }
    }),
  );
  return lines.filter((line): line is SetupLine => line !== null);
}

/** How many of the lines are done. */
export function doneCount(lines: SetupLine[]): number {
  return lines.filter((line) => line.done).length;
}
