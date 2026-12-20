// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A burst of events after a reconnect on a bad link: the list and the open
// window are read one read at a time, an older answer never lays over a
// newer one, what comes in the open chat is marked read about once a second,
// and a read that changed one message draws only that one anew.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { MessengerMessage } from '../api';

type Msg = { id: string; chat_id: string; created_at: number; direction?: string; content_type?: string; status?: string };

const api = vi.hoisted(() => {
  const state = {
    /** The messages of each chat, the newest last. */
    chats: {} as Record<string, Msg[]>,
    /** When set, every read of the list waits until the test answers it. */
    holdList: false,
    /** When set, every read of a page waits until the test answers it. */
    holdPages: false,
    listAnswers: [] as ((v: unknown) => void)[],
    pageAnswers: [] as (() => void)[],
    listInFlight: 0,
    listMost: 0,
    pageInFlight: 0,
    pageMost: 0,
    marks: [] as { chat: string; at: number }[],
  };
  const page = (chat: string, before: number | undefined, limit: number) => {
    const older = (state.chats[chat] ?? []).filter((m) => before === undefined || m.created_at < before);
    return older.slice(Math.max(0, older.length - limit)).map((m) => ({ ...m }));
  };
  const messages = vi.fn((chat: string, before: number | undefined, limit: number) => {
    if (!state.holdPages) return Promise.resolve(page(chat, before, limit));
    state.pageInFlight++;
    state.pageMost = Math.max(state.pageMost, state.pageInFlight);
    return new Promise((done) =>
      state.pageAnswers.push(() => {
        state.pageInFlight--;
        // What the store holds when the read answers, as the runtime would read it.
        done(page(chat, before, limit));
      }),
    );
  });
  const list = vi.fn((_all: boolean) => {
    if (!state.holdList) return Promise.resolve([]);
    state.listInFlight++;
    state.listMost = Math.max(state.listMost, state.listInFlight);
    return new Promise((done) =>
      state.listAnswers.push((v) => {
        state.listInFlight--;
        done(v);
      }),
    );
  });
  const markRead = vi.fn(async (chat: string) => {
    state.marks.push({ chat, at: Date.now() });
  });
  return { state, messages, list, markRead };
});
vi.mock('../api', () => ({
  messengerApi: {
    chats: { messages: api.messages, markRead: api.markRead, list: api.list, open: vi.fn(async () => ({ id: 'dm:x' })), delete: vi.fn(async () => {}) },
    profiles: { request: vi.fn(async () => {}) },
  },
}));
vi.mock('../store.svelte', () => ({ messengerStore: { refreshContacts: vi.fn(async () => {}) } }));

const { chatStore, insertByTime } = await import('./chatStore.svelte');

const msg = (chat: string, n: number, extra: Partial<Msg> = {}): Msg => ({
  id: `${chat}-${n}`,
  chat_id: chat,
  created_at: n,
  direction: 'in',
  content_type: 'text',
  status: 'received',
  ...extra,
});
const ev = (name: string, payload: unknown) => ({ name, payload }) as never;
const row = (id: string, n: number) => ({ id, unread: 0, kind: 'group', last_preview: `p${n}`, last_message_at: n, mode: 'group' });

/** The answer the test gives to the oldest read of the list under way. */
async function answerList(v: unknown) {
  api.state.listAnswers.shift()!(v);
  await vi.advanceTimersByTimeAsync(0);
}
/** The oldest read of a page under way answers. */
async function answerPage() {
  api.state.pageAnswers.shift()!();
  await vi.advanceTimersByTimeAsync(0);
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('document', { visibilityState: 'visible' });
  chatStore.reset();
  Object.assign(api.state, {
    chats: {},
    holdList: false,
    holdPages: false,
    listAnswers: [],
    pageAnswers: [],
    listInFlight: 0,
    listMost: 0,
    pageInFlight: 0,
    pageMost: 0,
    marks: [],
  });
  api.messages.mockClear();
  api.list.mockClear();
  api.markRead.mockClear();
});
afterEach(() => {
  chatStore.reset();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('a burst of messages and the list of chats', () => {
  it('never reads the list twice at once, and shows the last answer', async () => {
    api.state.holdList = true;
    // 50 messages over 2.5 s while every read of the list takes long.
    for (let i = 0; i < 50; i++) {
      chatStore.handleEvent(ev('dm.message', { message: msg('group:other', i) }));
      await vi.advanceTimersByTimeAsync(50);
      if (i % 20 === 19 && api.state.listAnswers.length) await answerList([row('group:other', i)]);
    }
    while (api.state.listAnswers.length) {
      await answerList([row('group:other', 100 + api.list.mock.calls.length)]);
      await vi.advanceTimersByTimeAsync(1000);
    }
    expect(api.state.listMost).toBe(1);
    // A read per answer the test gave, and one more for what came after the last of them: never a read per message.
    expect(api.list.mock.calls.length).toBeLessThanOrEqual(4);
    const last = 100 + api.list.mock.calls.length;
    expect(chatStore.chats.map((c) => c.last_message_at)).toEqual([last]);
  });

  it('an older answer of the list never lays over a newer one', async () => {
    api.state.holdList = true;
    const first = chatStore.loadChats();
    const second = chatStore.loadChats();
    const [older, newer] = api.state.listAnswers.splice(0);
    // The newer read answers first, the older one last.
    newer([row('group:b', 2)]);
    await second;
    older([row('group:a', 1)]);
    await first;
    expect(chatStore.chats.map((c) => c.id)).toEqual(['group:b']);
  });
});

describe('a burst of updates and the open window', () => {
  beforeEach(async () => {
    api.state.chats['dm:x'] = Array.from({ length: 60 }, (_, n) => msg('dm:x', n + 1, { direction: 'out', status: 'queued' }));
    chatStore.chats = [{ id: 'dm:x', unread: 0, kind: 'dm', last_preview: 'x' } as never];
    await chatStore.open('dm:x');
    api.messages.mockClear();
  });

  it('never reads the window twice at once on dm.updated and chat.receipt', async () => {
    api.state.holdPages = true;
    for (let i = 0; i < 50; i++) {
      // The outbox drains: each message goes out, a receipt follows.
      api.state.chats['dm:x'][59 - (i % 50)].status = 'sent';
      chatStore.handleEvent(ev(i % 2 ? 'chat.receipt' : 'dm.updated', { chat_id: 'dm:x' }));
      await vi.advanceTimersByTimeAsync(40);
      if (i % 15 === 14 && api.state.pageAnswers.length) await answerPage();
    }
    while (api.state.pageAnswers.length) {
      await answerPage();
      await vi.advanceTimersByTimeAsync(1000);
    }
    expect(api.state.pageMost).toBe(1);
    expect(api.messages.mock.calls.length).toBeLessThanOrEqual(5);
    // The last state was read: every message sent.
    expect(chatStore.messages.filter((m) => m.status === 'sent').length).toBe(50);
  });

  it('an older answer of the window never lays over a newer one', async () => {
    api.state.holdPages = true;
    const first = chatStore.reloadWindow();
    api.state.chats['dm:x'][59].status = 'sent';
    const second = chatStore.reloadWindow();
    // The newer read answers first.
    api.state.pageAnswers.pop()!();
    await second;
    api.state.chats['dm:x'][59].status = 'failed';
    api.state.pageAnswers.shift()!();
    await first;
    expect(chatStore.messages.at(-1)?.status).toBe('sent');
  });

  it('a read that changed one message keeps the objects of all the others', async () => {
    const before = [...chatStore.messages];
    expect(before).toHaveLength(50);
    await chatStore.reloadWindow();
    // Nothing changed: not even the list is new.
    expect(chatStore.messages.every((m, i) => m === before[i])).toBe(true);
    api.state.chats['dm:x'][55].status = 'sent';
    await chatStore.reloadWindow();
    const changed = chatStore.messages.map((m, i) => (m === before[i] ? null : m.id)).filter(Boolean);
    expect(changed).toEqual(['dm:x-56']);
    expect(chatStore.messages[45].status).toBe('sent');
  });

  it('the same message coming again leaves its object as it is', async () => {
    const before = chatStore.messages[49];
    chatStore.handleEvent(ev('dm.message', { message: { ...api.state.chats['dm:x'][59] } }));
    expect(chatStore.messages[49]).toBe(before);
    chatStore.handleEvent(ev('dm.message', { message: { ...api.state.chats['dm:x'][59], status: 'sent' } }));
    expect(chatStore.messages[49]).not.toBe(before);
    expect(chatStore.messages[49].status).toBe('sent');
  });
});

describe('the list keeps the rows that did not change', () => {
  it('only the changed chat is a new object', async () => {
    api.state.holdList = true;
    const reading = chatStore.loadChats();
    await answerList([row('group:a', 1), row('group:b', 2), row('group:c', 3)]);
    await reading;
    const before = [...chatStore.chats];
    const again = chatStore.loadChats();
    await answerList([row('group:a', 1), row('group:b', 5), row('group:c', 3)]);
    await again;
    expect(chatStore.chats[0]).toBe(before[0]);
    expect(chatStore.chats[1]).not.toBe(before[1]);
    expect(chatStore.chats[1].last_message_at).toBe(5);
    expect(chatStore.chats[2]).toBe(before[2]);
  });
});

describe('marking the open chat read', () => {
  beforeEach(async () => {
    api.state.chats['dm:x'] = [msg('dm:x', 1)];
    api.state.chats['dm:y'] = [msg('dm:y', 1)];
    chatStore.chats = [{ id: 'dm:x', unread: 0, kind: 'dm', last_preview: 'x' }, { id: 'dm:y', unread: 0, kind: 'dm', last_preview: 'y' }] as never;
    await chatStore.open('dm:x');
    api.markRead.mockClear();
    api.state.marks = [];
  });

  it('30 messages in a second are one or two marks, the last message covered', async () => {
    let lastAt = 0;
    for (let i = 0; i < 30; i++) {
      chatStore.handleEvent(ev('dm.message', { message: msg('dm:x', 100 + i) }));
      lastAt = Date.now();
      await vi.advanceTimersByTimeAsync(33);
    }
    await vi.advanceTimersByTimeAsync(3000);
    expect(api.state.marks.length).toBeGreaterThanOrEqual(1);
    expect(api.state.marks.length).toBeLessThanOrEqual(2);
    expect(api.state.marks.every((m) => m.chat === 'dm:x')).toBe(true);
    expect(api.state.marks.at(-1)!.at).toBeGreaterThanOrEqual(lastAt);
  });

  it('a mark waiting when another chat opens goes to its own chat at once, and none to the new one', async () => {
    chatStore.handleEvent(ev('dm.message', { message: msg('dm:x', 100) }));
    await vi.advanceTimersByTimeAsync(0);
    chatStore.handleEvent(ev('dm.message', { message: msg('dm:x', 101) }));
    expect(api.state.marks).toHaveLength(1);
    // The second waits for the gap; the chat changes before it.
    await chatStore.open('dm:y');
    expect(api.state.marks.map((m) => m.chat)).toEqual(['dm:x', 'dm:x']);
    // A message of the chat left is not marked read; one of the chat open is, as its own.
    chatStore.handleEvent(ev('dm.message', { message: msg('dm:x', 102) }));
    chatStore.handleEvent(ev('dm.message', { message: msg('dm:y', 103) }));
    await vi.advanceTimersByTimeAsync(3000);
    expect(api.state.marks.map((m) => m.chat)).toEqual(['dm:x', 'dm:x', 'dm:y']);
  });

  it('nothing waits behind the lock', async () => {
    chatStore.handleEvent(ev('dm.message', { message: msg('dm:x', 100) }));
    await vi.advanceTimersByTimeAsync(0);
    chatStore.handleEvent(ev('dm.message', { message: msg('dm:x', 101) }));
    const { lockSight } = await import('./chatStore.svelte');
    lockSight.locked = true;
    try {
      chatStore.close();
      await vi.advanceTimersByTimeAsync(3000);
    } finally {
      lockSight.locked = false;
    }
    expect(api.state.marks).toHaveLength(1);
  });
});

describe('a message put into the window', () => {
  const byTime = (a: Msg, b: Msg) => a.created_at - b.created_at || a.id.localeCompare(b.id);
  const sorted = (list: Msg[]) => [...list].sort(byTime).map((m) => m.id);
  const ids = (list: MessengerMessage[]) => list.map((m) => m.id);
  const as = (list: Msg[]) => list as unknown as MessengerMessage[];

  it('stands where a sort puts it: in order, out of order, ties of time, an unsorted list', () => {
    // A small generator of its own: the same cases every run.
    let seed = 7;
    const rnd = (n: number) => ((seed = (seed * 1103515245 + 12345) % 2147483648) % n);
    for (let round = 0; round < 200; round++) {
      let list: Msg[] = [];
      const all: Msg[] = [];
      for (let k = 0; k < 30; k++) {
        const order = round % 3;
        const at = order === 0 ? k : order === 1 ? rnd(10) : 30 - k;
        const m = { id: `m${rnd(1000)}-${k}`, chat_id: 'c', created_at: at };
        all.push(m);
        list = insertByTime(as(list), as([m])[0]) as unknown as Msg[];
        expect(list.map((x) => x.id)).toEqual(sorted(all));
      }
    }
    // A list not in order (a page as the runtime ordered it) is sorted whole, as before.
    const messy = [{ id: 'b', chat_id: 'c', created_at: 5 }, { id: 'a', chat_id: 'c', created_at: 1 }];
    const m = { id: 'z', chat_id: 'c', created_at: 9 };
    expect(ids(insertByTime(as(messy), as([m])[0]))).toEqual(sorted([...messy, m]));
  });

  it('through the events: new ones in order and out of it, updates of shown ones', async () => {
    api.state.chats['group:g'] = [];
    chatStore.chats = [{ id: 'group:g', unread: 0, kind: 'group', last_preview: 'g' } as never];
    await chatStore.open('group:g');
    const seen = new Map<string, Msg>();
    const put = (m: Msg) => {
      seen.set(m.id, m);
      chatStore.handleEvent(ev('dm.message', { message: m }));
    };
    for (let n = 1; n <= 20; n++) put(msg('group:g', n * 10));
    put(msg('group:g', 55));
    put(msg('group:g', 5));
    put({ ...msg('group:g', 100), id: 'group:g-100b' });
    put({ ...msg('group:g', 100), id: 'group:g-099' });
    put({ ...msg('group:g', 50), status: 'failed' });
    put(msg('group:g', 300));
    expect(ids(chatStore.messages)).toEqual(sorted([...seen.values()]));
    expect(chatStore.messages.find((m) => m.id === 'group:g-50')?.status).toBe('failed');
  });
});
