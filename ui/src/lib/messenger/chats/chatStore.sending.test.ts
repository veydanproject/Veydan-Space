// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A text of mine is shown the moment it is sent, while the command waits
// (on a bad link it waits seconds for the relays), and the stored message
// takes its bubble's place: never two, never lost by a read of the window.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { MessengerMessage } from '../api';

type Msg = Partial<MessengerMessage> & { id: string; chat_id: string; created_at: number };

const api = vi.hoisted(() => {
  const state = {
    /** The messages each chat has stored, the newest last. */
    chats: {} as Record<string, Msg[]>,
    /** The sends under way, in the order they were asked: the test answers each. */
    sends: [] as { to: string; text: string; reply?: string; fmt: unknown; ok: (m: unknown) => void; no: (e: unknown) => void }[],
    holdPages: false,
    pageAnswers: [] as (() => void)[],
  };
  const page = (chat: string, before: number | undefined, limit: number) => {
    const older = (state.chats[chat] ?? []).filter((m) => before === undefined || m.created_at < before);
    return older.slice(Math.max(0, older.length - limit)).map((m) => ({ ...m }));
  };
  const messages = vi.fn((chat: string, before: number | undefined, limit: number) => {
    if (!state.holdPages) return Promise.resolve(page(chat, before, limit));
    return new Promise((done) => state.pageAnswers.push(() => done(page(chat, before, limit))));
  });
  const sendText = vi.fn(
    (to: string, text: string, reply?: string, fmt?: unknown) =>
      new Promise((ok, no) => state.sends.push({ to, text, reply, fmt, ok, no })),
  );
  const del = vi.fn(async () => {});
  const retry = vi.fn(async () => {});
  const edit = vi.fn(async () => ({}));
  const react = vi.fn(async () => ({}));
  return { state, messages, sendText, del, retry, edit, react };
});
vi.mock('../api', () => ({
  messengerApi: {
    chats: { messages: api.messages, markRead: vi.fn(async () => {}), list: vi.fn(async () => []), open: vi.fn(async () => ({ id: 'dm:x' })) },
    dm: { sendText: api.sendText, delete: api.del, retry: api.retry, edit: api.edit, react: api.react },
    profiles: { request: vi.fn(async () => {}) },
  },
}));
vi.mock('../store.svelte', () => ({ messengerStore: { refreshContacts: vi.fn(async () => {}) } }));

const { chatStore } = await import('./chatStore.svelte');
const { buildTimeline } = await import('../content/timeline');
const { isSending } = await import('./sending');

const ME = 'ab'.repeat(32);
const PEER = 'cd'.repeat(32);
const T0 = 1_800_000_000;

const stored = (chat: string, id: string, at: number, extra: Partial<MessengerMessage> = {}): MessengerMessage => ({
  id, chat_id: chat, direction: 'out', status: 'queued', content_type: 'text', text: 'hi', sender_pubkey: ME, reply_to: null,
  created_at: at, queued_at: at, edited_at: null, deleted: false, failure_reason: null, media: null, delivered_at: null, read_at: null,
  seen_by: [], reactions: [], ...extra,
});
const ev = (name: string, payload: unknown) => ({ name, payload }) as never;
/** The runtime stored `m`: the next read has it, and (unless told not to) the event says so. */
function store(m: MessengerMessage, event = true) {
  (api.state.chats[m.chat_id] ??= []).push(m);
  if (event) chatStore.handleEvent(ev('dm.message', { message: m }));
}
const ids = () => chatStore.messages.map((m) => m.id);
const keys = () => buildTimeline(chatStore.messages, { many: false }).filter((i) => i.type === 'bubble').map((i) => i.id);
/** The command of the oldest send under way answers `m`, or refuses. */
async function answer(m: MessengerMessage | Error, which = 0) {
  const s = api.state.sends.splice(which, 1)[0];
  if (m instanceof Error) s.no(m);
  else s.ok(m);
  await vi.advanceTimersByTimeAsync(0);
}

beforeEach(async () => {
  vi.useFakeTimers();
  vi.setSystemTime(T0 * 1000);
  vi.stubGlobal('document', { visibilityState: 'visible' });
  chatStore.reset();
  Object.assign(api.state, { chats: {}, sends: [], holdPages: false, pageAnswers: [] });
  for (const f of [api.messages, api.sendText, api.del, api.retry, api.edit, api.react]) f.mockClear();
  api.state.chats['dm:x'] = [
    stored('dm:x', 'in-1', T0 - 100, { direction: 'in', status: 'received', sender_pubkey: PEER, text: 'hello' }),
    stored('dm:x', 'out-1', T0 - 50, { status: 'sent', text: 'earlier' }),
  ];
  api.state.chats['dm:y'] = [stored('dm:y', 'y-1', T0 - 10, { direction: 'in', status: 'received', sender_pubkey: PEER })];
  chatStore.chats = [
    { id: 'dm:x', kind: 'dm', peer_pubkey: PEER, unread: 0, is_contact: true, last_preview: 'x' },
    { id: 'dm:y', kind: 'dm', peer_pubkey: PEER, unread: 0, is_contact: true, last_preview: 'y' },
    { id: 'group:g', kind: 'group', unread: 0, last_preview: 'g' },
  ] as never;
  await chatStore.open('dm:x');
});
afterEach(() => {
  chatStore.reset();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('a text of mine on its way', () => {
  it('is shown before the command answers, queued, at the tail, and the view goes down to it', async () => {
    const tick = chatStore.tailTick;
    const sent = chatStore.send('hi');
    expect(api.sendText).toHaveBeenCalledTimes(1);
    const last = chatStore.messages.at(-1)!;
    expect(isSending(last)).toBe(true);
    expect(last).toMatchObject({ chat_id: 'dm:x', direction: 'out', status: 'queued', content_type: 'text', text: 'hi', sender_pubkey: ME, reply_to: null, created_at: T0, queued_at: T0 });
    expect(chatStore.tailTick).toBe(tick + 1);
    await answer(stored('dm:x', 'real-1', T0));
    await expect(sent).resolves.toMatchObject({ id: 'real-1' });
  });

  it('is replaced in place by the stored message: one bubble, the same place, the same key, no second scroll', async () => {
    const sent = chatStore.send('hi');
    const at = chatStore.messages.length - 1;
    const local = chatStore.messages[at].id;
    const key = keys().at(-1);
    const tick = chatStore.tailTick;
    await answer(stored('dm:x', 'real-1', T0));
    await sent;
    expect(ids()).toEqual(['in-1', 'out-1', 'real-1']);
    expect(chatStore.messages[at].id).toBe('real-1');
    expect(chatStore.messages.some((m) => m.id === local)).toBe(false);
    expect(keys().at(-1)).toBe(key);
    expect(chatStore.tailTick).toBe(tick);
  });

  it('the event of the stored message before the command answers fills the same bubble: never two', async () => {
    const sent = chatStore.send('hi');
    const key = keys().at(-1);
    const tick = chatStore.tailTick;
    const real = stored('dm:x', 'real-1', T0);
    store(real);
    expect(ids()).toEqual(['in-1', 'out-1', 'real-1']);
    expect(keys().at(-1)).toBe(key);
    // The runtime's next word on it (a relay took it) is the same message, updated.
    chatStore.handleEvent(ev('dm.message', { message: { ...real, status: 'sent' } }));
    await answer({ ...real, status: 'sent' });
    await sent;
    expect(ids()).toEqual(['in-1', 'out-1', 'real-1']);
    expect(chatStore.messages.at(-1)!.status).toBe('sent');
    expect(chatStore.tailTick).toBe(tick);
  });

  it('three quick sends answered out of order keep their order, each its own message', async () => {
    const a = chatStore.send('one');
    const b = chatStore.send('two');
    const c = chatStore.send('three');
    expect(chatStore.messages.slice(-3).map((m) => m.text)).toEqual(['one', 'two', 'three']);
    const k = keys().slice(-3);
    await answer(stored('dm:x', 'r3', T0, { text: 'three' }), 2);
    await answer(stored('dm:x', 'r1', T0, { text: 'one' }), 0);
    expect(chatStore.messages.slice(-3).map((m) => m.text)).toEqual(['one', 'two', 'three']);
    await answer(stored('dm:x', 'r2', T0, { text: 'two' }), 0);
    await Promise.all([a, b, c]);
    expect(ids()).toEqual(['in-1', 'out-1', 'r1', 'r2', 'r3']);
    expect(keys().slice(-3)).toEqual(k);
  });

  it('the same words twice: events and answers crossed still end with each message once', async () => {
    const a = chatStore.send('ok');
    const b = chatStore.send('ok');
    // The second send is stored first; its event fills the oldest bubble of these words.
    store(stored('dm:x', 'rb', T0, { text: 'ok' }));
    expect(chatStore.messages.filter((m) => m.text === 'ok')).toHaveLength(2);
    await answer(stored('dm:x', 'ra', T0, { text: 'ok' }), 0);
    expect(chatStore.messages.filter((m) => m.text === 'ok').map((m) => m.id).sort()).toEqual(['ra', 'rb']);
    await answer(stored('dm:x', 'rb', T0, { text: 'ok' }), 0);
    await Promise.all([a, b]);
    expect(chatStore.messages.filter((m) => m.text === 'ok').map((m) => m.id).sort()).toEqual(['ra', 'rb']);
    expect(chatStore.messages.some(isSending)).toBe(false);
  });

  it('the same words again soon after: a read that has only the first one\'s message leaves the second bubble alone', async () => {
    const a = chatStore.send('ok');
    const first = stored('dm:x', 'm1', T0, { text: 'ok' });
    store(first, false);
    await answer(first);
    await a;
    const firstKey = keys().at(-1);
    vi.advanceTimersByTime(2_000);
    const b = chatStore.send('ok');
    const secondKey = keys().at(-1);
    expect(secondKey).not.toBe(firstKey);
    // The window is read before the second is stored: the page holds the first one's message only.
    await chatStore.reloadWindow();
    expect(chatStore.messages.filter(isSending)).toHaveLength(1);
    expect(keys().slice(-2)).toEqual([firstKey, secondKey]);
    // An event of the first one again (a relay sends it once more) does not take the second bubble either.
    chatStore.handleEvent(ev('dm.message', { message: { ...first, status: 'sent' } }));
    expect(keys().slice(-2)).toEqual([firstKey, secondKey]);
    const second = stored('dm:x', 'm2', T0 + 2, { text: 'ok' });
    store(second);
    expect(ids()).toEqual(['in-1', 'out-1', 'm1', 'm2']);
    expect(keys().slice(-2)).toEqual([firstKey, secondKey]);
    await answer(second);
    await b;
    expect(ids()).toEqual(['in-1', 'out-1', 'm1', 'm2']);
    expect(keys().slice(-2)).toEqual([firstKey, secondKey]);
    expect(chatStore.messages.some(isSending)).toBe(false);
  });

  it('a read of the window and a chat left and opened again while it waits: still shown, once', async () => {
    const sent = chatStore.send('hi');
    await chatStore.reloadWindow();
    expect(chatStore.messages.filter(isSending)).toHaveLength(1);
    expect(chatStore.messages.at(-1)!.text).toBe('hi');
    await chatStore.open('dm:y');
    expect(chatStore.messages.some(isSending)).toBe(false);
    await chatStore.open('dm:x');
    expect(chatStore.messages.filter(isSending)).toHaveLength(1);
    expect(ids().slice(0, 2)).toEqual(['in-1', 'out-1']);
    // A read under way when the stored message comes does not bring the bubble back beside it.
    api.state.holdPages = true;
    const reading = chatStore.reloadWindow();
    await answer(stored('dm:x', 'real-1', T0));
    api.state.pageAnswers.shift()!();
    await reading;
    await sent;
    expect(ids()).toEqual(['in-1', 'out-1', 'real-1']);
  });

  it('a read that has the stored message no event told of puts it in the bubble\'s place', async () => {
    const sent = chatStore.send('hi');
    const key = keys().at(-1);
    store(stored('dm:x', 'real-1', T0), false);
    await chatStore.reloadWindow();
    expect(ids()).toEqual(['in-1', 'out-1', 'real-1']);
    expect(keys().at(-1)).toBe(key);
    await answer(stored('dm:x', 'real-1', T0));
    await sent;
    expect(ids()).toEqual(['in-1', 'out-1', 'real-1']);
  });

  it('refused: the bubble goes and the refusal reaches the caller', async () => {
    const sent = chatStore.send('hi');
    const caught = sent.catch((e: Error) => e);
    expect(chatStore.messages.some(isSending)).toBe(true);
    await answer(new Error('relationship_blocked'));
    expect(((await caught) as Error).message).toBe('relationship_blocked');
    expect(ids()).toEqual(['in-1', 'out-1']);
  });

  it('carries the answer and the Markdown as the stored message will', async () => {
    api.state.chats['dm:x'].push(stored('dm:x', 'in-2', T0 - 20, { direction: 'in', status: 'received', sender_pubkey: PEER, text: 'a  long\nquestion' }));
    await chatStore.reloadWindow();
    const sent = chatStore.send('**yes**', 'in-2', 'md');
    expect(api.sendText).toHaveBeenLastCalledWith('cd'.repeat(32), '**yes**', 'in-2', 'md');
    const local = chatStore.messages.at(-1)!;
    expect(local.fmt).toBe('md');
    expect(local.reply_to).toEqual({ id: 'in-2', sender_pubkey: PEER, text: 'a long question', deleted: false, content_type: 'text' });
    await answer(stored('dm:x', 'real-1', T0, { text: '**yes**', fmt: 'md', reply_to: local.reply_to }));
    await sent;
    expect(chatStore.messages.at(-1)).toMatchObject({ id: 'real-1', fmt: 'md' });
    expect(chatStore.messages.filter((m) => m.reply_to?.id === 'in-2')).toHaveLength(1);
  });

  it('in a group as in a chat of two', async () => {
    api.state.chats['group:g'] = [stored('group:g', 'g-1', T0 - 30, { status: 'sent', text: 'before' })];
    await chatStore.open('group:g');
    const sent = chatStore.send('to all');
    expect(api.sendText.mock.lastCall![0]).toBe('group:g');
    expect(chatStore.messages.at(-1)).toMatchObject({ chat_id: 'group:g', text: 'to all', status: 'queued' });
    store(stored('group:g', 'gr-1', T0, { text: 'to all' }));
    await answer(stored('group:g', 'gr-1', T0, { text: 'to all' }));
    await sent;
    expect(ids()).toEqual(['g-1', 'gr-1']);
  });

  it('a reset drops it, and the answer of the account that was is not shown', async () => {
    const sent = chatStore.send('hi');
    chatStore.reset();
    expect(chatStore.messages).toEqual([]);
    await chatStore.open('dm:y');
    await answer(stored('dm:x', 'real-1', T0));
    await sent;
    expect(ids()).toEqual(['y-1']);
    await chatStore.open('dm:x');
    expect(chatStore.messages.some(isSending)).toBe(false);
  });

  it('no command ever gets its id', async () => {
    const sent = chatStore.send('hi');
    const id = chatStore.messages.at(-1)!.id;
    await chatStore.remove(id, true);
    await chatStore.removeMany([id]);
    await chatStore.retry(id);
    await chatStore.edit(id, 'x');
    await chatStore.react(id, '👍');
    for (const f of [api.del, api.retry, api.edit, api.react]) expect(f).not.toHaveBeenCalled();
    await answer(stored('dm:x', 'real-1', T0));
    await sent;
  });
});
