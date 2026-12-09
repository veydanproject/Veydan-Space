// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { CloudStaleReason, CloudTrustees } from '$lib/cloud/api';

const info = vi.fn();
vi.mock('$lib/core/ui/toast.svelte', () => ({ toast: { info: (m: string) => info(m) } }));

import { forgetStaleTold, noteStale, showsDelivery, staleKey, staleNotice, trusteeMark } from '$lib/cloud/social.svelte';

const set: CloudTrustees = {
  configured: true, k: 2, n: 3, generation: 1,
  people: [{ pubkey: '11'.repeat(32), name: 'Ann', index: 1, health: 'alive', acked_at: 1, checked_at: 1_791_000_000, owed: false }],
  acked: 3, alive: 3, checked_at: 1_791_000_000, stale: false,
};
const stale = (reason: CloudStaleReason | null | undefined): CloudTrustees => ({ ...set, stale: true, stale_reason: reason });
const tr = (key: string) => key;

describe('a stale set of trusted people', () => {
  beforeEach(() => {
    info.mockReset();
    forgetStaleTold();
  });

  it('has a sentence of its own for each reason, and the way on the contract allows', () => {
    expect(staleKey('superseded')).toBe('cloud_trustees_stale_superseded');
    expect(staleKey('turned_off')).toBe('cloud_trustees_stale_turned_off');
    expect(staleKey('turned_off_here')).toBe('cloud_trustees_stale_turned_off_here');
    // No reason told (an older backend): read as replaced.
    expect(staleKey(null)).toBe('cloud_trustees_stale_superseded');
    expect(staleNotice(stale('superseded'))).toEqual({ key: 'cloud_trustees_stale_superseded', hint: true, action: 'setup' });
    expect(staleNotice(stale('turned_off'))).toEqual({ key: 'cloud_trustees_stale_turned_off', hint: true, action: 'setup' });
    // Turning off here did not finish: the sentence says try again, and the action is «turn off».
    expect(staleNotice(stale('turned_off_here'))).toEqual({ key: 'cloud_trustees_stale_turned_off_here', hint: false, action: 'disable' });
    expect(staleNotice(set)).toBeNull();
    expect(staleNotice({ ...stale('superseded'), configured: false })).toBeNull();
  });

  it('shows no delivered, alive or per-person marks, whatever the reason', () => {
    for (const reason of ['superseded', 'turned_off', 'turned_off_here', null] as const) {
      expect(showsDelivery(stale(reason))).toBe(false);
      expect(trusteeMark(stale(reason), set.people[0])).toBeNull();
    }
    expect(trusteeMark(set, set.people[0])).not.toBeNull();
  });

  it('is told once, quietly, when a reissue or its confirmation went stale', () => {
    noteStale(undefined, tr);
    noteStale(null, tr);
    expect(info).not.toHaveBeenCalled();
    // The words, then their confirmation, both carry the reason: one toast, with the sentence of the reason.
    noteStale('turned_off', tr);
    noteStale('turned_off', tr);
    expect(info).toHaveBeenCalledTimes(1);
    expect(info).toHaveBeenCalledWith('cloud_trustees_stale_turned_off');
    // Another reason is another thing to tell; and once the set stands again the same one is told anew.
    noteStale('superseded', tr);
    expect(info).toHaveBeenCalledTimes(2);
    forgetStaleTold();
    noteStale('superseded', tr);
    expect(info).toHaveBeenCalledTimes(3);
  });
});
