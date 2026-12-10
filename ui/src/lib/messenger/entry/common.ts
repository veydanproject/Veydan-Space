// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the messenger module is regardless of the shell (platform-spec 11.1).
// The module imports from the core only the types of this description, the
// ui primitives, i18n and Icon (6.3), so it stays extractable.

import type { AccountLink, ModuleDef } from '$lib/core/module';
import { profileLabel } from '../api';
import { messengerStore } from '../store.svelte';
import { pqStore } from '../pq/pqStore.svelte';
import { goneCopy } from '../pq/logic';
import { BASE } from '../mobile/routes';
import AccountStep from '../onboarding/AccountStep.svelte';
import ProfileStep from '../onboarding/ProfileStep.svelte';
import { incomingLinks } from '../incoming/incomingStore.svelte';
import { shareStore } from '../share/shareStore.svelte';
import { bugSender } from '../shared/bug';

/** The key, a copy of it said to be kept, and the servers are here: the account of this device is whole. */
async function hasAccount(): Promise<boolean> {
  await messengerStore.ensureLoaded().catch(() => {});
  return !!messengerStore.identity && !messengerStore.pendingBackup && !messengerStore.backupOwed && !!messengerStore.serversMode;
}

/**
 * The settings of the messenger, where the profile, the servers and the
 * copy of the key are: a screen of its own on a phone, a pane of the page
 * on a computer.
 */
export function accountLinks(settingsHref: string): () => Promise<AccountLink[]> {
  return async () => {
    if (!(await hasAccount())) return [];
    return [
      { id: 'profile', title: 'msg_account_profile', icon: 'user', href: settingsHref },
      {
        id: 'servers',
        title: 'msg_account_servers',
        icon: 'server-2',
        href: settingsHref,
        value: messengerStore.serversMode === 'own' ? 'msg_ob_servers_own' : 'msg_ob_servers_veydan',
      },
      { id: 'key', title: 'msg_account_key', icon: 'file-export', href: settingsHref },
    ];
  };
}

export const common: Omit<ModuleDef, 'nav' | 'settings'> = {
  id: 'messenger',
  title: 'nav_messenger',
  icon: 'message-circle',
  routes: [BASE],
  // The messenger's key on this device is kept under the lock's key: a vault reset loses it too, and the protection key
  // with it (D19): whether a copy of that one is kept is said as the status has it now (row 24).
  vaultBoxes: ['messenger'],
  vaultResetNote: () => {
    const gone = goneCopy(pqStore.status);
    return ['pw_reset_confirm_messenger', ...(gone === 'kept' ? (['msg_pq_gone_kept'] as const) : gone === 'none' ? (['msg_pq_gone_none'] as const) : [])];
  },
  // The first start: the account, after the modules and before sync, then its name and picture once it is there.
  onboarding: [
    // The app closed on the copy of a new key, before «I have saved it»: the first start opens again here (F1 of the
    // second QA of 2026-12-10), where a new copy is made.
    { id: 'account', title: 'msg_ob_step', order: 20, component: AccountStep, owed: () => messengerStore.backupOwed },
    {
      id: 'profile',
      title: 'msg_ob_profile_step',
      order: 25,
      component: ProfileStep,
      visible: () => !!messengerStore.identity && !messengerStore.pendingBackup && !messengerStore.backupOwed && !!messengerStore.serversMode,
    },
  ],
  // Passed by at the first start, the account waits on the card «Finish setting up».
  setup: [{ id: 'account', order: 10, title: 'msg_setup_account', icon: 'user', href: () => BASE, step: 'account', done: hasAccount }],
  // A link clicked outside the app is a card of the messenger: read once its runtime runs.
  links: { ready: () => !!messengerStore.status?.runtime, read: incomingLinks.read },
  // What another app shares into Veydan goes to a chat: the chooser is the messenger's, shown once its runtime runs.
  shares: { order: 10, ready: () => !!messengerStore.status?.runtime, show: (share, others) => shareStore.offer(share, others) },
  // A bug report goes to the project as a report of a person does.
  bug: bugSender,
};

/** The messenger owns the key of the account: who it is, for the settings and the page «Account». */
export function accountOf(settingsHref: string): NonNullable<ModuleDef['account']> {
  return {
    profile: async () => {
      await messengerStore.ensureLoaded().catch(() => {});
      const identity = messengerStore.identity;
      return identity ? { npub: identity.npub, name: profileLabel(messengerStore.ownProfile) } : null;
    },
    createHref: BASE,
    links: accountLinks(settingsHref),
  };
}

/** The one navigation entry: shown while the module is switched on and its runtime started. */
export const navItem = {
  id: 'messenger',
  title: 'nav_messenger',
  icon: 'message-circle',
  href: BASE,
  visible: () => messengerStore.visible,
  badge: () => messengerStore.unread,
} as const;
