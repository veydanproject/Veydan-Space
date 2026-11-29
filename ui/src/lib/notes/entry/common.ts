// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What the notes module is regardless of the shell (platform-spec 11.1).

import type { ModuleDef } from '$lib/core/module';
import { noteEntities } from '$lib/notes/entities';
import { labelKinds } from '$lib/notes/mobile/labels.svelte';
import { notesStore } from '$lib/notes/store/notes.svelte';
import { createNoteFrom } from '$lib/notes/share';

export const common: Omit<ModuleDef, 'nav' | 'settings'> = {
  id: 'notes',
  title: 'nav_notes',
  icon: 'notes',
  routes: ['/notes', '/search'],
  // Without the browser module the notes answer for workspaces and profiles from the labels they keep.
  entities: [...noteEntities, ...labelKinds],
  demo: true,
  // Attachments travel through the vault as large files.
  syncsFiles: true,
  // The shortcuts of the note editor (Settings → Hotkeys).
  hotkeys: ['editor'],
  // What another app shares into Veydan becomes a note: the way where the
  // notes are alone (Notes), a place «Новая заметка» in the messenger's chooser (Space).
  shares: {
    order: 50,
    ready: () => true,
    show: (share) => createNoteFrom(share),
    alt: { title: 'note_share_new', icon: 'notes', take: createNoteFrom },
  },
  reloaders: {
    note_tag: () => notesStore.loaded ? notesStore.refreshTags() : Promise.resolve(),
    note_folder: () => notesStore.loaded ? notesStore.refreshFolders() : Promise.resolve(),
    note_smart_view: () => notesStore.loaded ? notesStore.refreshSmartViews() : Promise.resolve(),
    note_meta: () => notesStore.loaded ? notesStore.refresh() : Promise.resolve(),
  },
};
