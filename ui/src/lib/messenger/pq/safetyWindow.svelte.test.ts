// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The window of a safety code as its page runs it (SafetyCode.svelte): the view of the person comes from the store of
// the page, read again on the events of the messenger, and the word goes to `messenger_pq_verify`. №7 of the review of
// 2026-12-12: a key that comes while the window is open must not let the person confirm a code nobody compared.

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readable } from 'svelte/store';
import type { PqMark, PqPeerView } from '../api';

const peerView = vi.fn<(peer: string) => Promise<PqPeerView>>();
const verify = vi.fn<(peer: string, qr: string | null, shown: string | null) => Promise<void>>();
vi.mock('../api', () => ({
  messengerApi: {
    pq: {
      peer: (p: string) => peerView(p),
      verify: (p: string, qr: string | null, shown: string | null) => verify(p, qr, shown),
      chatMark: () => Promise.resolve<PqMark>({ protected: true, shown: true }),
      keyChanges: () => Promise.resolve([]),
    },
  },
  // As the app words a refusal: the sentence of its word (pq/codes.ts), here the word itself.
  messengerError: (e: unknown) => String((e as { message?: unknown })?.message ?? e),
}));
vi.mock('$lib/core/ui/toast.svelte', () => ({ toast: { info: () => {}, success: () => {} } }));
vi.mock('$lib/core/i18n', () => ({ t: readable((key: string) => key) }));

const PEER = 'a'.repeat(64);
/** The person as the page read them when the window opened, and after their key changed. */
const BEFORE: PqPeerView = {
  way: 'hybrid', key: { generation: 1, mark: 'f'.repeat(64), first_seen_at: 1, confirmed_at: 2 }, changes: [],
  code: Array(12).fill('11111'), code_mark: '1'.repeat(64), qr: '<svg>1</svg>', verified_at: null, verified_lost: false,
};
const AFTER: PqPeerView = {
  ...BEFORE, key: { generation: 2, mark: 'e'.repeat(64), first_seen_at: 3, confirmed_at: 3 }, changes: [{ from_gen: 1, to_gen: 2, at: 3 }],
  code: Array(12).fill('22222'), code_mark: '2'.repeat(64), qr: '<svg>2</svg>',
};

/** The store of the page with the person read, and a window opened on it as SafetyCode.svelte opens it. */
async function opened() {
  vi.resetModules();
  const { pqStore } = await import('./pqStore.svelte');
  const { SafetyWindow } = await import('./safetyWindow.svelte');
  pqStore.peerView(PEER);
  await vi.waitFor(() => expect(pqStore.peerView(PEER)).not.toBeNull());
  const win = new SafetyWindow(() => PEER, () => pqStore.peerView(PEER), () => void pqStore.loadPeerView(PEER));
  return { store: pqStore, win };
}

describe('the window of a safety code', () => {
  beforeEach(() => {
    peerView.mockReset();
    verify.mockReset();
    peerView.mockResolvedValue(BEFORE);
    verify.mockResolvedValue(undefined);
  });

  it('confirms the code it showed, on its mark', async () => {
    const { win } = await opened();
    expect(win.shown.groups).toEqual(BEFORE.code);
    expect(win.moved).toBe(false);
    expect(await win.verify(null)).toBe(true);
    expect(verify).toHaveBeenCalledWith(PEER, null, BEFORE.code_mark);
  });

  it('keeps its digits when a key comes while it is open, takes no word on them, and compares the new code anew', async () => {
    const { store, win } = await opened();
    // Their key changes while the two compare: the page hears it and reads the person again.
    peerView.mockResolvedValue(AFTER);
    store.handleEvent({ name: 'pq.key_changed', payload: { pubkey: PEER, from_gen: 1, to_gen: 2, at: 3 } });
    await vi.waitFor(() => expect(store.peerView(PEER)?.code_mark).toBe(AFTER.code_mark));
    expect(win.shown.groups).toEqual(BEFORE.code);
    expect(win.moved).toBe(true);
    // «Коды совпадают» confirms nothing: the code compared is gone, and nothing goes to the messenger.
    expect(await win.verify(null)).toBe(false);
    expect(verify).not.toHaveBeenCalled();
    // The person asks for the new code and compares it: the word is on it.
    expect(win.renewable).toBe(true);
    win.renew();
    expect(win.shown.groups).toEqual(AFTER.code);
    expect(win.moved).toBe(false);
    expect(await win.verify(null)).toBe(true);
    expect(verify).toHaveBeenCalledTimes(1);
    expect(verify).toHaveBeenCalledWith(PEER, null, AFTER.code_mark);
  });

  it('takes the refusal of a word on a code that moved a moment before the tap as the same news, never as «another code»', async () => {
    const { store, win } = await opened();
    // The key came, the event is still on its way: the messenger refuses the word on the code shown.
    peerView.mockResolvedValue(AFTER);
    verify.mockRejectedValueOnce({ code: 'other', message: 'pq_code_mismatch' });
    expect(await win.verify(null)).toBe(false);
    expect(verify).toHaveBeenCalledWith(PEER, null, BEFORE.code_mark);
    expect(win.moved).toBe(true);
    expect(win.error).toBe('');
    // The page reads the person again, and the new code is there to be shown.
    await vi.waitFor(() => expect(store.peerView(PEER)?.code_mark).toBe(AFTER.code_mark));
    expect(win.renewable).toBe(true);
    win.renew();
    expect(win.moved).toBe(false);
  });

  it('leaves the QR of their screen to the messenger, and tells its refusal as it is', async () => {
    const { win } = await opened();
    const qr = `veydan:safety:1:${'ab'.repeat(64)}`;
    verify.mockRejectedValueOnce({ code: 'other', message: 'pq_code_mismatch' });
    expect(await win.verify(qr)).toBe(false);
    expect(verify).toHaveBeenCalledWith(PEER, qr, null);
    expect(win.moved).toBe(false);
    expect(win.error).toBe('pq_code_mismatch');
  });
});
