// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The sheet of the paperclip keeps its panel while messages come in. The list
// of chats is read again at every incoming message (and a receipt, a read on
// another device…), so the open chat reaches the composer as a new object with
// the same id; a context made anew from it made the sheet issue a new ticket
// and the panel was made again: the chosen photos and a shot just taken by the
// camera were lost (seen on Chat 5.3.1, 2026-12-17). Svelte's client build, so
// the effects really run.

import { flushSync } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';
import type { AttachContext } from '../seams/attach.svelte';
import { composerContext } from './context.svelte';
import buttonSource from '../media/AttachButton.svelte?raw';
import sheetSource from './AttachSheet.svelte?raw';

const fixed = { accepts: ['files'], limits: { maxBytes: 1, maxCount: 64 } } satisfies Omit<AttachContext, 'surface' | 'chatId'>;

let stop = () => {};
afterEach(() => stop());

/**
 * The open chat as the store gives it (`chatStore.active`), the context as `make` builds it
 * from `chat.id` (ChatWindow passes `chatId={chat.id}`: a getter, read anew every time),
 * and how many times an effect that reads it as the sheet's ticket does has run.
 */
function composer(make: (chatId: () => string) => () => AttachContext) {
  const store = $state({ chat: { id: 'a', unread: 0 } });
  const seen = { runs: 0, ctx: [] as AttachContext[] };
  stop = $effect.root(() => {
    const ctxOf = make(() => store.chat.id);
    $effect(() => {
      const ctx = ctxOf();
      ctx.chatId;
      seen.runs++;
      seen.ctx.push(ctx);
    });
  });
  flushSync();
  return { store, seen };
}

describe('the context of a composer', () => {
  it('stays the same object when the chat comes back anew with the same id', () => {
    const { store, seen } = composer((id) => composerContext(() => 'dm', id, fixed));
    // An incoming message: the list is read again, the chat is a new object.
    store.chat = { id: 'a', unread: 1 };
    flushSync();
    store.chat = { id: 'a', unread: 0 };
    flushSync();
    expect(seen.runs).toBe(1);
    expect(seen.ctx[0]).toMatchObject({ surface: 'dm', chatId: 'a', ...fixed });
  });

  it('is new when the composer moves to another chat', () => {
    const { store, seen } = composer((id) => composerContext(() => 'dm', id, fixed));
    store.chat = { id: 'b', unread: 0 };
    flushSync();
    expect(seen.runs).toBe(2);
    expect(seen.ctx[1]).not.toBe(seen.ctx[0]);
    expect(seen.ctx[1].chatId).toBe('b');
  });

  it('made as the button made it before, ran again at every read of the list (what the test catches)', () => {
    const { store, seen } = composer((id) => {
      const ctx = $derived<AttachContext>({ surface: 'dm', chatId: id(), ...fixed });
      return () => ctx;
    });
    store.chat = { id: 'a', unread: 1 };
    flushSync();
    expect(seen.runs).toBe(2);
  });

  it('is what the button gives, and the sheet follows the chat by its value', () => {
    expect(buttonSource).toContain('composerContext(() => surface, () => chatId,');
    expect(buttonSource).not.toMatch(/\$derived\(\{\s*surface,\s*chatId/);
    expect(sheetSource).toContain('const chatId = $derived(ctx.chatId);');
    // Both effects of the chat read the value, not the object it came in.
    expect(sheetSource.match(/^\s*ctx\.chatId;$/m)).toBeNull();
    expect(sheetSource).not.toContain('const chat = ctx.chatId;');
  });
});
