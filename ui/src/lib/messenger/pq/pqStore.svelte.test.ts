// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readable } from 'svelte/store';
import type { PqMark, PqPeerView, PqStatus } from '../api';

const status = vi.fn<() => Promise<PqStatus>>();
const chatMark = vi.fn<(peer: string) => Promise<PqMark>>();
const groupMark = vi.fn<(id: string) => Promise<PqMark>>();
const hasCloud = vi.fn<() => Promise<boolean>>();
const keyChanges = vi.fn<(peer: string) => Promise<{ from_gen: number; to_gen: number; at: number }[]>>();
const peerView = vi.fn<(peer: string) => Promise<PqPeerView>>();
const info = vi.fn();
vi.mock('../api', () => ({
  messengerApi: { pq: { status: () => status(), chatMark: (p: string) => chatMark(p), groupMark: (g: string) => groupMark(g), hasCloud: () => hasCloud(), keyChanges: (p: string) => keyChanges(p), peer: (p: string) => peerView(p) } },
}));
vi.mock('$lib/core/ui/toast.svelte', () => ({ toast: { info: (m: string) => info(m) } }));
vi.mock('$lib/core/i18n', () => ({ t: readable((key: string, p?: Record<string, string>) => `${key}:${p?.n ?? ''}`) }));

const ready: PqStatus = {
  state: 'ready', holds_secret: true, generation: 2, record_generation: 2, unreadable: false,
  backup_generation: null, backup_predates: false, escrow_generation: null, escrow_predates: false,
  escrow_withheld: null, pending: 0, opened_earlier: 0,
};
const PEER = 'a'.repeat(64);
const VIEW: PqPeerView = { way: 'hybrid', key: { generation: 1, mark: 'f'.repeat(64), first_seen_at: 1, confirmed_at: 2 }, changes: [], code: Array(12).fill('00000'), qr: null, verified_at: null, verified_lost: false };

function memoryStorage() {
  const kept = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => kept.get(k) ?? null,
    setItem: (k: string, v: string) => void kept.set(k, v),
  });
}

async function fresh() {
  vi.resetModules();
  return (await import('./pqStore.svelte')).pqStore;
}

describe('pqStore', () => {
  beforeEach(() => {
    memoryStorage();
    for (const m of [status, chatMark, groupMark, hasCloud, info, keyChanges, peerView]) m.mockReset();
    keyChanges.mockResolvedValue([]);
    status.mockResolvedValue(ready);
    hasCloud.mockResolvedValue(false);
    chatMark.mockResolvedValue({ protected: true, shown: true });
    groupMark.mockResolvedValue({ protected: true, shown: true });
    peerView.mockResolvedValue(VIEW);
  });

  it('shows the mandatory screen from the status, and never again once finished, also after a restart', async () => {
    const store = await fresh();
    await store.load('me');
    expect(store.screen).toBe('copy');
    status.mockResolvedValue({ ...ready, backup_generation: 2 });
    await store.reload();
    store.finish();
    expect(store.screen).toBeNull();
    // The app starts again: the same account is still done.
    const again = await fresh();
    await again.load('me');
    expect(again.screen).toBeNull();
    // Another account has its own screen.
    await again.load('someone-else');
    expect(again.screen).toBe('copy');
  });

  // F1 of the QA of 2026-12-10: a new account whose kept backup carries the protection key has nothing to deal with.
  it('takes the screen as dealt with for an account whose kept backup carries the key, before and after the load', async () => {
    const created: PqStatus = { ...ready, generation: 1, record_generation: null, state: 'unpublished', backup_generation: 1, origin: 'created' };
    status.mockResolvedValue(created);
    const store = await fresh();
    await store.load('new');
    expect(store.screen).toBe('copy');
    store.doneAt('new', 1);
    expect(store.screen).toBeNull();
    // Marked before the store read the account (the backup kept before the first load), and after a restart.
    const again = await fresh();
    again.doneAt('other', 1);
    await again.load('other');
    expect(again.screen).toBeNull();
    // A later generation asks again.
    status.mockResolvedValue({ ...created, generation: 2, record_generation: 2, state: 'ready' });
    await again.reload();
    expect(again.screen).toBe('copy');
  });

  it('puts the confirming off for the strip, and the strip asks for it again', async () => {
    status.mockResolvedValue({ ...ready, state: 'needs_confirm', holds_secret: false });
    const store = await fresh();
    await store.load('me');
    expect(store.screen).toBe('confirm');
    store.postpone();
    expect(store.screen).toBeNull();
    store.reconfirm();
    expect(store.screen).toBe('confirm');
  });

  it('counts the words of the relays that came, per peer, so a refused send can be offered again', async () => {
    const store = await fresh();
    store.handleEvent({ name: 'pq.peer_word', payload: { peer: PEER, key: true } });
    store.handleEvent({ name: 'pq.peer_word', payload: { peer: PEER, key: false, server: 's1' } });
    store.handleEvent({ name: 'pq.peer_word', payload: { peer: 'b'.repeat(64), key: true } });
    expect(store.peerWords[PEER]).toBe(2);
    expect(store.peerWords['b'.repeat(64)]).toBe(1);
  });

  it('counts a word for one peer only for that peer: another chat does not see it', async () => {
    const store = await fresh();
    store.handleEvent({ name: 'pq.peer_word', payload: { peer: 'b'.repeat(64), key: true } });
    expect(store.peerWords[PEER] ?? 0).toBe(0);
  });

  it('reads the mark of the chat again when the seal of the peer changed', async () => {
    const store = await fresh();
    expect(store.chatMark(PEER)).toBeNull();
    await vi.waitFor(() => expect(store.chatMark(PEER)).toEqual({ protected: true, shown: true }));
    expect(chatMark).toHaveBeenCalledTimes(1);
    chatMark.mockResolvedValue({ protected: false, shown: false, peer_classical: true });
    store.handleEvent({ name: 'pq.peer_seal', payload: { peer: PEER, classical: true } });
    await vi.waitFor(() => expect(store.chatMark(PEER)?.peer_classical).toBe(true));
    expect(chatMark).toHaveBeenCalledTimes(2);
  });

  it('keeps `applies` of a group from `group.pq` and reads its mark again', async () => {
    const store = await fresh();
    store.handleEvent({ name: 'group.pq', payload: { group_id: 'g1', applies: false, protected: false, missing: [], waits_for_secret: false } });
    expect(store.groupApplies.g1).toBe(false);
    await vi.waitFor(() => expect(groupMark).toHaveBeenCalledWith('g1'));
  });

  it('says how many messages opened, once, and reads the status again', async () => {
    const store = await fresh();
    store.handleEvent({ name: 'pq.opened', payload: { count: 12 } });
    expect(info).toHaveBeenCalledWith('msg_pq_opened:12');
    store.handleEvent({ name: 'pq.opened', payload: { count: 0 } });
    expect(info).toHaveBeenCalledTimes(1);
  });

  it('follows the count that waits', async () => {
    const store = await fresh();
    await store.load('me');
    store.handleEvent({ name: 'pq.pending', payload: { count: 4 } });
    expect(store.status?.pending).toBe(4);
  });

  it('stores the generation it was done for: a new generation brings the screen back', async () => {
    const store = await fresh();
    status.mockResolvedValue({ ...ready, backup_generation: 2 });
    await store.load('me');
    store.finish();
    expect(JSON.parse(localStorage.getItem('veydan.pq.required.me') ?? 'null')).toEqual({ generation: 2 });
    expect(store.screen).toBeNull();
    status.mockResolvedValue({ ...ready, generation: 3, record_generation: 3, backup_generation: 2, backup_predates: true });
    await store.reload();
    expect(store.screen).toBe('copy');
  });

  it('shows no screen when the status fails or is no status, and reads it whole again at the next `pq.state`', async () => {
    status.mockRejectedValueOnce(new Error('messenger_stopped'));
    const store = await fresh();
    await store.load('me');
    expect(store.status).toBeNull();
    expect(store.screen).toBeNull();
    // A preview answers `[]` for a command it does not know.
    status.mockResolvedValueOnce([] as unknown as PqStatus);
    await store.load('me');
    expect(store.screen).toBeNull();
    status.mockResolvedValue(ready);
    hasCloud.mockResolvedValue(true);
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready' } });
    await vi.waitFor(() => expect(store.screen).toBe('copy'));
    expect(store.cloud).toBe(true);
  });

  it('reads the marks it knows again on `pq.state`, and the mark of a peer on its word or its key change', async () => {
    const store = await fresh();
    store.chatMark(PEER);
    await vi.waitFor(() => expect(store.chatMark(PEER)).not.toBeNull());
    expect(chatMark).toHaveBeenCalledTimes(1);
    chatMark.mockResolvedValue({ protected: false, shown: false });
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready' } });
    await vi.waitFor(() => expect(store.chatMark(PEER)?.shown).toBe(false));
    expect(chatMark).toHaveBeenCalledTimes(2);
    chatMark.mockResolvedValue({ protected: true, shown: true });
    store.handleEvent({ name: 'pq.peer_word', payload: { peer: PEER, key: true } });
    await vi.waitFor(() => expect(store.chatMark(PEER)?.shown).toBe(true));
    expect(chatMark).toHaveBeenCalledTimes(3);
    chatMark.mockResolvedValue({ protected: false, shown: false });
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: PEER, from_gen: 1, to_gen: 2, at: 1 } });
    await vi.waitFor(() => expect(store.chatMark(PEER)?.shown).toBe(false));
    expect(chatMark).toHaveBeenCalledTimes(4);
    // The key of a person with no chat open is not asked for.
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: 'c'.repeat(64), from_gen: 1, to_gen: 2, at: 1 } });
    expect(chatMark).toHaveBeenCalledTimes(4);
  });

  it('reads the view of a person once, and again on their check, a key change, their word or seal and pq.state; a person never asked waits', async () => {
    const store = await fresh();
    store.peerView(PEER);
    await vi.waitFor(() => expect(store.peerView(PEER)).not.toBeNull());
    expect(peerView).toHaveBeenCalledTimes(1);
    peerView.mockResolvedValue({ ...VIEW, verified_at: 10 });
    store.handleEvent({ name: 'pq.verified', payload: { peer: PEER } });
    await vi.waitFor(() => expect(store.peerView(PEER)?.verified_at).toBe(10));
    expect(peerView).toHaveBeenCalledTimes(2);
    peerView.mockResolvedValue({ ...VIEW, verified_at: 10, verified_lost: true });
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: PEER, from_gen: 1, to_gen: 2, at: 3 } });
    await vi.waitFor(() => expect(store.peerView(PEER)?.verified_lost).toBe(true));
    expect(peerView).toHaveBeenCalledTimes(3);
    store.handleEvent({ name: 'pq.peer_seal', payload: { peer: PEER } });
    await vi.waitFor(() => expect(peerView).toHaveBeenCalledTimes(4));
    store.handleEvent({ name: 'pq.peer_word', payload: { peer: PEER, key: true } });
    await vi.waitFor(() => expect(peerView).toHaveBeenCalledTimes(5));
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready' } });
    await vi.waitFor(() => expect(peerView).toHaveBeenCalledTimes(6));
    // A person never asked is read when first shown: no event reads them.
    const other = 'c'.repeat(64);
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: other, from_gen: 1, to_gen: 2, at: 3 } });
    store.handleEvent({ name: 'pq.peer_seal', payload: { peer: other } });
    store.handleEvent({ name: 'pq.verified', payload: { peer: other } });
    expect(peerView).toHaveBeenCalledTimes(6);
    // A reset forgets them all.
    store.reset();
    expect(store.peerViews).toEqual({});
  });

  it('keeps every person read at once on pq.state, the newest answer of each, and nothing that answers after a reset', async () => {
    const store = await fresh();
    const other = 'c'.repeat(64);
    store.peerView(PEER);
    store.peerView(other);
    await vi.waitFor(() => expect(Object.keys(store.peerViews)).toHaveLength(2));
    // Both read again at once, answers in the opposite order: both are kept.
    const answers: Record<string, (v: PqPeerView) => void> = {};
    peerView.mockImplementation((p: string) => new Promise((resolve) => (answers[p] = resolve)));
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready' } });
    await vi.waitFor(() => expect(Object.keys(answers)).toHaveLength(2));
    answers[other]({ ...VIEW, verified_lost: true });
    answers[PEER]({ ...VIEW, verified_lost: true });
    await vi.waitFor(() => expect(store.peerViews[PEER]?.verified_lost && store.peerViews[other]?.verified_lost).toBe(true));
    // An older read that answers after a newer one is dropped.
    const slow: ((v: PqPeerView) => void)[] = [];
    peerView.mockImplementation(() => new Promise((resolve) => slow.push(resolve)));
    void store.loadPeerView(PEER);
    void store.loadPeerView(PEER);
    await vi.waitFor(() => expect(slow).toHaveLength(2));
    slow[1]({ ...VIEW, verified_at: 7 });
    await vi.waitFor(() => expect(store.peerViews[PEER]?.verified_at).toBe(7));
    slow[0]({ ...VIEW, verified_at: 1 });
    await Promise.resolve();
    expect(store.peerViews[PEER]?.verified_at).toBe(7);
    // A read in flight at a reset writes nothing of the account before.
    void store.loadPeerView(PEER);
    await vi.waitFor(() => expect(slow).toHaveLength(3));
    store.reset();
    slow[2]({ ...VIEW, verified_at: 9 });
    await Promise.resolve();
    expect(store.peerViews).toEqual({});
  });

  it('a failed read of a person shows nothing and is asked again once at the next look', async () => {
    const store = await fresh();
    peerView.mockRejectedValueOnce(new Error('unknown command'));
    expect(store.peerView(PEER)).toBeNull();
    await vi.waitFor(() => expect(peerView).toHaveBeenCalledTimes(1));
    await Promise.resolve();
    store.peerView(PEER);
    await vi.waitFor(() => expect(store.peerView(PEER)).not.toBeNull());
    expect(peerView).toHaveBeenCalledTimes(2);
  });

  it('asks again once, at the next open of the chat, for a mark that failed', async () => {
    const store = await fresh();
    chatMark.mockRejectedValueOnce(new Error('busy')).mockResolvedValue({ protected: true, shown: true });
    expect(store.chatMark(PEER)).toBeNull();
    await vi.waitFor(() => expect(chatMark).toHaveBeenCalledTimes(1));
    await Promise.resolve();
    // The next open.
    store.chatMark(PEER);
    await vi.waitFor(() => expect(store.chatMark(PEER)).toEqual({ protected: true, shown: true }));
    expect(chatMark).toHaveBeenCalledTimes(2);
    // And a mark that failed twice is left alone until an event says something changed.
    chatMark.mockReset();
    chatMark.mockRejectedValue(new Error('busy'));
    const other = 'd'.repeat(64);
    store.chatMark(other);
    await vi.waitFor(() => expect(chatMark).toHaveBeenCalledTimes(1));
    await Promise.resolve();
    store.chatMark(other);
    await vi.waitFor(() => expect(chatMark).toHaveBeenCalledTimes(2));
    await Promise.resolve();
    store.chatMark(other);
    store.chatMark(other);
    expect(chatMark).toHaveBeenCalledTimes(2);
  });

  it('reads a failed status once more after a minute or at the next focus, and no more', async () => {
    vi.useFakeTimers();
    const focus: Array<() => void> = [];
    vi.stubGlobal('addEventListener', (_: string, f: () => void) => focus.push(f));
    vi.stubGlobal('removeEventListener', () => {});
    try {
      status.mockRejectedValue(new Error('messenger_stopped'));
      const store = await fresh();
      await store.load('me');
      expect(status).toHaveBeenCalledTimes(1);
      expect(store.screen).toBeNull();
      status.mockResolvedValue(ready);
      // Not before the minute.
      await vi.advanceTimersByTimeAsync(59_000);
      expect(status).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(2_000);
      expect(status).toHaveBeenCalledTimes(2);
      expect(store.screen).toBe('copy');
      // A second failure does not loop: it waits for `pq.state`.
      const again = await fresh();
      status.mockRejectedValue(new Error('x'));
      await again.load('me');
      await vi.advanceTimersByTimeAsync(61_000);
      await vi.advanceTimersByTimeAsync(300_000);
      expect(status.mock.calls.length).toBe(4);
    } finally {
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });

  it('retries a failed status at the next focus of the window', async () => {
    vi.useFakeTimers();
    const focus: Array<() => void> = [];
    vi.stubGlobal('addEventListener', (_: string, f: () => void) => focus.push(f));
    vi.stubGlobal('removeEventListener', () => {});
    try {
      status.mockRejectedValueOnce(new Error('x')).mockResolvedValue(ready);
      const store = await fresh();
      await store.load('me');
      expect(store.screen).toBeNull();
      focus[0]?.();
      await vi.advanceTimersByTimeAsync(0);
      await vi.waitFor(() => expect(store.screen).toBe('copy'));
    } finally {
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });

  it('shows the wait while the status says the protection is being turned on', async () => {
    status.mockResolvedValue({ ...ready, state: 'off', holds_secret: false, generation: null, enabling: 'relays_unreachable' });
    const store = await fresh();
    await store.load('me');
    expect(store.screen).toBe('wait');
    status.mockResolvedValue({ ...ready, origin: 'created' });
    await store.reload();
    expect(store.screen).toBe('copy');
    status.mockResolvedValue({ ...ready, origin: 'link' });
    await store.reload();
    expect(store.screen).toBeNull();
  });

  const off: PqStatus = { ...ready, state: 'off', holds_secret: false, generation: null };

  it('lets the person put a wait off, keeps the strip, and brings the screen back when the wait changes', async () => {
    status.mockResolvedValue({ ...off, enabling: 'relays_unreachable' });
    const store = await fresh();
    await store.load('me');
    expect(store.screen).toBe('wait');
    store.postponeWait();
    expect(store.screen).toBeNull();
    expect(store.postponedWait).toBe('relays_unreachable');
    // Another word of the wait (the servers answered, but only some): the screen is back by itself.
    store.handleEvent({ name: 'pq.state', payload: { state: 'off', enabling: 'relay_silent', enabling_relays: ['wss://a.example/'] } } as never);
    expect(store.screen).toBe('wait');
    expect(store.status?.enabling_relays).toEqual(['wss://a.example/']);
    store.postponeWait();
    expect(store.screen).toBeNull();
    // The wait is over: nothing is remembered, and a new one is shown again.
    store.handleEvent({ name: 'pq.state', payload: { state: 'off', enabling: null } } as never);
    expect(store.screen).toBeNull();
    expect(store.postponedWait).toBeNull();
    store.handleEvent({ name: 'pq.state', payload: { state: 'off', enabling: 'relay_silent' } } as never);
    expect(store.screen).toBe('wait');
  });

  it('shows nothing for off with enabling null', async () => {
    status.mockResolvedValue({ ...off, enabling: null });
    const store = await fresh();
    await store.load('me');
    expect(store.screen).toBeNull();
  });

  it('puts the copies of pq.copies in without reading the status again, and asks for the copy screen when both are forgotten', async () => {
    status.mockResolvedValue({ ...ready, escrow_generation: 1, escrow_predates: true });
    const store = await fresh();
    await store.load('me');
    expect(store.screen).toBe('copy');
    const reads = status.mock.calls.length;
    store.handleEvent({ name: 'pq.copies', payload: { backup_generation: null, escrow_generation: 2 } } as never);
    expect(store.status?.escrow_generation).toBe(2);
    expect(store.status?.escrow_predates).toBe(false);
    expect(status.mock.calls.length).toBe(reads);
    store.finish();
    expect(store.screen).toBeNull();
    // The device took another secret by itself: both copies forgotten, the state stays `ready`.
    store.handleEvent({ name: 'pq.copies', payload: { backup_generation: null, escrow_generation: null } } as never);
    expect(store.status?.state).toBe('ready');
    expect(store.screen).toBe('copy');
  });

  it('reads the changes of a key from the command, oldest first, and adds one for each event once', async () => {
    const store = await fresh();
    await store.load('me');
    keyChanges.mockResolvedValue([{ from_gen: 1, to_gen: 2, at: 10 }, { from_gen: 3, to_gen: 3, at: 20 }]);
    await store.loadKeyChanges(PEER);
    expect(keyChanges).toHaveBeenCalledWith(PEER);
    expect(store.keyChanges[PEER]).toEqual([{ from_gen: 1, to_gen: 2, at: 10 }, { from_gen: 3, to_gen: 3, at: 20 }]);
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: PEER, from_gen: 4, to_gen: 4, at: 30 } } as never);
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: PEER, from_gen: 4, to_gen: 4, at: 30 } } as never);
    expect(store.keyChanges[PEER]).toHaveLength(3);
    expect(store.keyChanges[PEER][2]).toEqual({ from_gen: 4, to_gen: 4, at: 30 });
    // Read again (the chat opened once more): the same changes are not doubled.
    await store.loadKeyChanges(PEER);
    expect(store.keyChanges[PEER]).toHaveLength(3);
    store.reset();
    expect(store.keyChanges[PEER]).toBeUndefined();
  });

  it('a failed read of the changes shows nothing and throws nothing', async () => {
    const store = await fresh();
    keyChanges.mockRejectedValue(new Error('busy'));
    await expect(store.loadKeyChanges(PEER)).resolves.toBeUndefined();
    expect(store.keyChanges[PEER]).toBeUndefined();
    keyChanges.mockResolvedValue('nonsense' as never);
    await expect(store.loadKeyChanges(PEER)).resolves.toBeUndefined();
    expect(store.keyChanges[PEER]).toBeUndefined();
  });

  it('tells a switched secret once per event, quietly, and reads the status again; not for a state without it', async () => {
    const store = await fresh();
    await store.load('me');
    const reads = status.mock.calls.length;
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready' } } as never);
    expect(info).not.toHaveBeenCalled();
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready', switched: false } } as never);
    expect(info).not.toHaveBeenCalled();
    store.handleEvent({ name: 'pq.state', payload: { state: 'ready', switched: true } } as never);
    expect(info).toHaveBeenCalledTimes(1);
    expect(info).toHaveBeenCalledWith('msg_pq_switched:');
    await vi.waitFor(() => expect(status.mock.calls.length).toBeGreaterThan(reads + 1));
    store.handleEvent({ name: 'pq.state', payload: { state: 'unpublished', switched: true } } as never);
    expect(info).toHaveBeenCalledTimes(2);
  });

  it('takes what an unpublished device waits for from pq.state, at once; null clears it; no wait screen for it', async () => {
    const store = await fresh();
    status.mockResolvedValue({ ...ready, state: 'unpublished', backup_generation: 2 });
    await store.load('me');
    store.finish();
    store.handleEvent({ name: 'pq.state', payload: { state: 'unpublished', enabling: 'relay_silent', enabling_relays: ['a.example'] } } as never);
    expect(store.status?.state).toBe('unpublished');
    expect(store.status?.enabling).toBe('relay_silent');
    expect(store.status?.enabling_relays).toEqual(['a.example']);
    expect(store.screen).toBeNull();
    store.handleEvent({ name: 'pq.state', payload: { state: 'unpublished', enabling: null } } as never);
    expect(store.status?.enabling).toBeNull();
    expect(store.screen).toBeNull();
  });

  // R1 of the second QA of 2026-12-10: read once at the start, «has Cloud» stayed false behind the lock and before Cloud
  // was turned on, and the row of the 12 words never came.
  it('reads whether the account has Cloud again when asked, the newest answer winning, and a reset forgets it', async () => {
    const store = await fresh();
    // The start, behind the lock: the module says no account.
    await store.load('me');
    expect(store.cloud).toBe(false);
    // The lock opened (or Cloud was turned on): read again.
    hasCloud.mockResolvedValue(true);
    await store.readCloud();
    expect(store.cloud).toBe(true);
    // A status read alone does not ask the module (it is a request to the server): what was read stays.
    hasCloud.mockResolvedValue(false);
    await store.reload();
    expect(store.cloud).toBe(true);
    // Two reads at once: the one asked last decides, whichever answers first.
    let slow: (v: boolean) => void = () => {};
    hasCloud.mockImplementationOnce(() => new Promise<boolean>((r) => (slow = r)));
    const first = store.readCloud();
    hasCloud.mockResolvedValueOnce(false);
    await store.readCloud();
    slow(true);
    await first;
    expect(store.cloud).toBe(false);
    // A read that fails is no Cloud (a product without the module).
    hasCloud.mockRejectedValueOnce(new Error('unknown command'));
    await store.readCloud();
    expect(store.cloud).toBe(false);
    // An answer that comes after a reset (another account, the module stopped) is not taken.
    hasCloud.mockImplementationOnce(() => new Promise<boolean>((r) => (slow = r)));
    const late = store.readCloud();
    store.reset();
    slow(true);
    await late;
    expect(store.cloud).toBe(false);
  });

  it('reads whether the account has Cloud after an activation or a restore that ended, and after a deletion', async () => {
    const { CLOUD_EVENTS, cloudEventChanges } = await import('./pqStore.svelte');
    expect([...CLOUD_EVENTS]).toEqual(['cloud://activation', 'cloud://restore', 'cloud://account-deleted']);
    expect(cloudEventChanges('cloud://activation', { phase: 'done' })).toBe(true);
    expect(cloudEventChanges('cloud://restore', { phase: 'done' })).toBe(true);
    expect(cloudEventChanges('cloud://account-deleted', { npub: 'x' })).toBe(true);
    expect(cloudEventChanges('cloud://account-deleted', null)).toBe(true);
    // On the way, or failed: nothing changed yet.
    for (const phase of ['asking', 'solving', 'activating', 'failed']) expect(cloudEventChanges('cloud://activation', { phase }), phase).toBe(false);
    for (const phase of ['reading', 'opening', 'vault', 'key_row', 'lock', 'identity']) expect(cloudEventChanges('cloud://restore', { phase }), phase).toBe(false);
    expect(cloudEventChanges('cloud://activation', null)).toBe(false);
    expect(cloudEventChanges('cloud://trustees', { phase: 'done' })).toBe(false);
  });
});
