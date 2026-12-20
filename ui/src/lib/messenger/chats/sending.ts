// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A text of mine is shown the moment it is sent, before the runtime stored
// it (on a bad link the command waits seconds for the relays): a message of
// the page with an id of its own, `local:sending:…`, that no command ever
// gets. When the stored message comes it takes that bubble's place, and the
// timeline keeps drawing it under the key the bubble had (`viewKey`), so it
// is not drawn anew nor rises in a second time.

import type { MessengerMessage, MessengerReplyPreview } from '../api';
import { readingOf } from '../content/markdown';

/** The id of a text on its way; the `local:` of it already keeps it from a reply, a reaction, a forward, an edit. */
export const SENDING_PREFIX = 'local:sending:';

/** A text of mine shown before the runtime has it: nothing that names a message may be done with it. */
export function isSending(m: Pick<MessengerMessage, 'id'> | string): boolean {
  return (typeof m === 'string' ? m : m.id).startsWith(SENDING_PREFIX);
}

/** What tells one send from another of the same chat: its words and what it answers. */
export function sendingSig(text: string, replyTo: string | null): string {
  return JSON.stringify([text.trim(), replyTo]);
}

/** The same of a message the runtime gave. */
export function sigOf(m: Pick<MessengerMessage, 'text' | 'reply_to'>): string {
  return sendingSig(m.text ?? '', m.reply_to?.id ?? null);
}

/** Of a quote: the words flat, cut at 120 (the runtime's `messenger_dm::view::preview`). */
function preview(text: string): string {
  const flat = text.split(/\s+/).filter(Boolean).join(' ');
  const chars = Array.from(flat);
  return chars.length > 120 ? `${chars.slice(0, 119).join('')}…` : flat;
}

/** The longest picture a quote carries (base64 of 16 KB), as the runtime checks it. */
const MAX_THUMB_B64 = Math.ceil((16 * 1024) / 3) * 4;

/**
 * The quote a reply to `quoted` carries, as the runtime makes it
 * (`messenger_dm::service`, `ReplyPreview`): the bubble keeps its shape
 * when the stored message comes. A message not in the window is a quote
 * without words until then.
 */
export function quoteOf(id: string, quoted: MessengerMessage | undefined): MessengerReplyPreview {
  if (!quoted) return { id, sender_pubkey: '', text: null, deleted: false, content_type: 'text' };
  const words = readingOf(quoted);
  const out: MessengerReplyPreview = {
    id,
    sender_pubkey: quoted.sender_pubkey,
    text: words == null ? null : preview(words),
    deleted: quoted.deleted,
    content_type: quoted.content_type,
  };
  const full = quoted.media;
  if (!quoted.deleted && quoted.content_type === 'media' && full) {
    const media: Record<string, unknown> = {};
    for (const k of ['kind', 'name', 'duration_ms']) if (full[k] !== undefined) media[k] = full[k];
    const thumb = full.thumb;
    if (['image', 'video', 'circle'].includes(full.kind as string) && typeof thumb === 'string' && thumb.startsWith('/9j/') && thumb.length <= MAX_THUMB_B64) {
      media.thumb = thumb;
    }
    out.media = media;
  }
  return out;
}

/** The key the timeline draws a message under: the bubble a stored text took the place of keeps its own. */
const keys = new Map<string, string>();

export function viewKey(id: string): string {
  return keys.get(id) ?? id;
}

export function keepViewKey(id: string, key: string): void {
  keys.set(id, key);
}

/** Another chat, another account: what the timeline drew is gone. */
export function forgetViewKeys(): void {
  keys.clear();
}
