// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the pass module is regardless of the shell (platform-spec 11.1).

import type { ModuleDef } from '$lib/core/module';
import { api } from '$lib/pass/api';
import { passEntities } from '$lib/pass/entities';
import { passwordStore } from '$lib/pass/store/passwords.svelte';
import { totpStore } from '$lib/pass/store/totp.svelte';

export const common: Omit<ModuleDef, 'nav' | 'settings'> = {
  id: 'pass',
  title: 'pw_title',
  icon: 'lock-password',
  routes: ['/passwords', '/totp', '/tools'],
  entities: passEntities,
  demo: true,
  reloaders: {
    totp: () => totpStore.loaded ? totpStore.refresh() : Promise.resolve(),
    password: () => passwordStore.loaded ? passwordStore.refresh() : Promise.resolve(),
    password_vault: async () => {
      const { appLock } = await import('$lib/core/lock/store.svelte');
      await appLock.refresh();
      if (passwordStore.loaded) await passwordStore.refresh();
    },
  },
  // The lock's last resort: the passwords no key at hand reads go, on every device, and the lock gets a new key
  // (section 8). `recoveryUnused`: the person's word that the recovery key of the vault is not to be had.
  vaultReset: (secret, recoveryUnused) => api.passwords.vaultReset(secret, recoveryUnused),
};
