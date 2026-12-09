// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The save of the data the notes give the screen of an update the network
// asks for (platform-spec 14.8, `ModuleDef.dataSave`): every note into one
// ZIP, at the place the save dialog gives. A computer's command alone
// (`note_export`). The notes alone: where the product keeps passwords or
// chats too, the screen says they are not in it (`part`).

import type { DataSave } from '$lib/core/module';
import { api } from '$lib/notes/api';

async function saveNotes(): Promise<string> {
  const { save } = await import('@tauri-apps/plugin-dialog');
  const dest = await save({ defaultPath: 'notes.zip', filters: [{ name: 'ZIP', extensions: ['zip'] }] });
  if (!dest) return '';
  const ids = (await api.notes.list()).map((n) => n.id);
  return (await api.notes.export(ids, dest, true)).path;
}

export const notesSave: DataSave = {
  title: 'update_required_save_notes',
  order: 20,
  run: saveNotes,
  part: true,
};
