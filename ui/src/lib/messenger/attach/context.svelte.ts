// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The context a composer gives the sheet of the paperclip (AttachButton →
// AttachSheet → the panel on show). A new object only when what it says
// changes: the list of chats is read again at every incoming message, a
// receipt, a read on another device, and the chat comes back to the composer
// as a new object with the same id. A context made anew from it made the
// sheet issue a new ticket, and the panel on show was made again: the photos
// chosen in the gallery and a shot just taken by the camera were gone.

import type { AttachContext, AttachSurface } from '../seams/attach.svelte';

/** `ctx()` keeps its object while `surface()` and `chatId()` give the same values. */
export function composerContext(
  surface: () => AttachSurface,
  chatId: () => string,
  fixed: Omit<AttachContext, 'surface' | 'chatId'>,
): () => AttachContext {
  // A derived primitive stops at an equal value: what reads it does not run again.
  const where = $derived(surface());
  const chat = $derived(chatId());
  const ctx = $derived<AttachContext>({ surface: where, chatId: chat, ...fixed });
  return () => ctx;
}
