// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Which of my messages may be edited: a text, or the caption of a photo,
// a video or a file once it has left. An upload on its way is swapped for
// a message with another id, so an edit of it would point at nothing.

import type { MessengerMessage } from '../api';
import { isSending } from '../chats/sending';

type Editable = Pick<MessengerMessage, 'id' | 'direction' | 'status' | 'content_type' | 'deleted'>;

/** Whether the Edit item is offered for `m`; `canSend`: this chat takes words from me now. */
export function canEdit(m: Editable, canSend: boolean): boolean {
  // `local:`: an upload, or a text shown before the runtime stored it (chats/sending.ts); neither has the id an edit names.
  if (m.direction !== 'out' || m.deleted || !canSend || m.id.startsWith('local:')) return false;
  if (m.content_type === 'text') return true;
  return m.content_type === 'media' && m.status !== 'uploading' && m.status !== 'paused' && m.status !== 'failed';
}

/**
 * My last message that ↑ in an empty field edits: the newest of mine that
 * may be edited and carries words. None while a text of mine newer than it
 * is still on its way (`isSending`): the person fixing what they have just
 * sent would otherwise overwrite the one before it. A file still going up,
 * or one that failed and stays, is passed over as it always was.
 */
export function lastEditable<M extends Editable & Pick<MessengerMessage, 'text'>>(messages: readonly M[], canSend: boolean): M | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m.direction !== 'out') continue;
    if (isSending(m)) return null;
    if (canEdit(m, canSend) && (m.content_type === 'text' || !!m.text)) return m;
  }
  return null;
}

/**
 * What an edit from the menu of `pressed` changes. An album's caption is
 * the text of one of its parts (the last one, as this app sends it), so
 * whichever part is pressed the caption is edited where it is.
 */
export function editTarget<M extends Pick<MessengerMessage, 'text'>>(pressed: M, album?: readonly M[]): M {
  if (!album?.length) return pressed;
  return album.findLast((x) => !!x.text?.trim()) ?? album[album.length - 1];
}
