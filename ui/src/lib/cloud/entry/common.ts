// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the Cloud module is regardless of the shell (internal/vcloud-plan.md
// 2.2): a service of the product that follows the messenger — no switch of
// its own, never the default module, not counted when a product is told to
// have one module. Its page (`/cloud`) is the page «Account» of the
// product: who the account is, its plan and room, sync, the ways back into
// it; it opens from the account at the top of the settings, in Space and
// in Chat alike, and has no tab of its own. It requires the messenger, so
// the registry keeps it off, its entries and its page with it, while the
// messenger is off.

import type { ModuleDef, SetupItem } from '$lib/core/module';
import { call } from '$lib/core/api';
import { setCloudSource, type CloudStatusView, type CloudUsageView } from '$lib/core/sync/cloud';
import { cloudApi } from '$lib/cloud/api';
import { acceptableOf, sentenceKey, vaultWordOf } from '$lib/cloud/vaultWords';
import { dropBotCards, takeBotCards } from '$lib/cloud/botCards';
import { dropPqWords, takePqWords } from '$lib/cloud/pqWordsSeam';
import { ensureAccount } from '$lib/cloud/ensure';
import RecoveryStep from '$lib/cloud/RecoveryStep.svelte';
import LockTrusted from '$lib/cloud/LockTrusted.svelte';
import { forgetLockRequest, lockRequestRunning } from '$lib/cloud/social.svelte';
import VaultReminder from '$lib/cloud/VaultReminder.svelte';
import { listenMoveReminder, moveReminder, readMoveReminderOnce, stopMoveReminder } from '$lib/cloud/moveReminder.svelte';

// The sync settings of the core ask the module of the account and its room
// (vcloud-plan.md 4.5, 4.7), and the first start has it make the account
// before it turns sync on. The commands are named here, in the module: a
// product without it (Notes, Pass) carries no name of them. A refusal of
// the vault met there (a join, the last error of the cycle) is said in the
// module's words, and `vault_downgraded` offers the person's word on the
// manifest the status names (cloud-recovery.md 14.2).
setCloudSource({
  status: () => call<CloudStatusView>('cloud_status'),
  usage: () => call<CloudUsageView>('cloud_usage'),
  ensure: () => ensureAccount(),
  vaultWord: (e) => {
    const code = vaultWordOf(e);
    return code ? { code, key: sentenceKey(code) } : null;
  },
  refusedManifest: async () => acceptableOf(await cloudApi.vaultStatus()),
});

/** The Recovery Key on the page «Account»: where it is issued. */
export const RECOVERY_HREF = '/cloud?section=recovery-key';

/**
 * The 12 words, left to set up after the first start (cloud-recovery.md
 * §6): a line of the card «Finish setting up», where the identity has an
 * account. What the device keeps answers, so listing it asks the server
 * nothing.
 */
const recoveryWords: SetupItem = {
  id: 'recovery-words',
  order: 30,
  title: 'cloud_setup_words',
  hint: 'cloud_setup_words_hint',
  icon: 'key',
  href: () => RECOVERY_HREF,
  step: 'recovery',
  visible: async () => (await cloudApi.limits()).plan !== null,
  // Words of the account count wherever they were issued: a device the account was brought to holds no key of them,
  // and its card asked the person to write down words the account has (F2 of the QA of 2026-12-10).
  done: async () => {
    const status = await cloudApi.recoveryStatus();
    return status.issued || status.words_elsewhere === true;
  },
};

export const common: Omit<ModuleDef, 'nav' | 'settings'> = {
  id: 'cloud',
  title: 'cloud_title',
  icon: 'cloud',
  routes: ['/cloud'],
  service: true,
  // The messenger signs and sends for the cloud (products.json `requires`).
  requires: ['messenger'],
  // The cards of the bot in its chat are worded and acted on by this module (the messenger's seam, cloud-recovery.md §10),
  // and so are the 12 words on the mandatory screen of the protection (seams/words, pq-plan.md D30).
  // The status of the vault the module tells is kept for the reminder of the re-encryption (row 233 of §11).
  start: async () => {
    await takeBotCards();
    takePqWords();
    void listenMoveReminder();
  },
  stop: () => {
    dropBotCards();
    dropPqWords();
    stopMoveReminder();
  },
  // A vault made before 5.3.0 still to be re-encrypted: said at the top of the settings and of the page of sync, with a
  // dot on «Настройки», where this device can do something and no re-encryption runs (pq-plan.md §11, row 233).
  // Opened before the module told anything in this run (a window opened again over a running app): the look, once.
  settingsNotice: { component: VaultReminder, shown: () => moveReminder.way !== null, seen: () => void readMoveReminderOnce() },
  // The last step of the first start: the Recovery Key, issued in the wizard itself.
  onboarding: [{ id: 'recovery', title: 'ob_step_protect', order: 40, component: RecoveryStep }],
  setup: [recoveryWords],
  // The boxes `cloud` (the 12 words kept here, the trusted people, the account as last heard) and
  // `recovery_shares` (the shares others gave this person) of the lock: giving up what is closed and the demo
  // data take them (platform-spec 8; the reset of the vault carries them to its new key). The account itself
  // is the server's and comes back with the key of the messenger.
  vaultBoxes: ['cloud', 'recovery_shares'],
  vaultResetNote: (lost) => [
    ...(lost.includes('cloud') ? (['cloud_vault_gone_words'] as const) : []),
    ...(lost.includes('recovery_shares') ? (['cloud_vault_gone_shares'] as const) : []),
  ],
  // «Забыл пароль» on the locked screen: the trusted people put the 12 words together (cloud-recovery.md §8.5).
  lockRecover: {
    title: 'cloud_lock_way',
    component: LockTrusted,
    running: lockRequestRunning,
    forget: forgetLockRequest,
  },
};
