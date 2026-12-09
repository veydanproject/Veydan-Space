// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The save of the data the backup gives the screen of an update the network
// asks for (platform-spec 14.8, `ModuleDef.dataSave`): the full encrypted
// backup of the data folder, into the folder and under the passphrase set in
// its settings — offered only when both are set.

import type { DataSave } from '$lib/core/module';
import { api } from '$lib/backup/api';

/** The backup reports by its events (`backup://done` with the path of the archive, `backup://error`). */
async function runBackup(): Promise<string> {
  const { listen } = await import('@tauri-apps/api/event');
  let unlisten: Array<() => void> = [];
  try {
    return await new Promise<string>((resolve, reject) => {
      void Promise.all([
        listen<string>('backup://done', (e) => resolve(e.payload)),
        listen<string>('backup://error', (e) => reject(e.payload)),
      ]).then((offs) => {
        unlisten = offs;
        api.backup.runNow().catch(reject);
      }, reject);
    });
  } finally {
    for (const off of unlisten) off();
  }
}

export const backupSave: DataSave = {
  title: 'update_required_save_backup',
  order: 10,
  ready: async () => {
    const cfg = await api.backup.getConfig();
    return !!cfg.dir && cfg.has_password;
  },
  run: runBackup,
};
