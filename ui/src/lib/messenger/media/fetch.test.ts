// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { MessengerTransferProgress, TransferStatus } from '../api';
import { fetching, handOutcome, startFetch } from './fetch';

const row = (status: TransferStatus, failure_reason: string | null = null, direction: 'up' | 'down' = 'down'): MessengerTransferProgress => ({
  transfer_id: 't1', message_id: 'm1', chat_id: 'c1', direction, status, done_bytes: 0, total_bytes: 2000, failure_reason,
  local_path: status === 'done' ? '/cache/a.bin' : null, stage: 'downloading', chunks_done: 0, chunks_total: 1, chunk_size: 65536,
  rate_bps: 0, eta_secs: null, retry_at_ms: null, attempt: 0, file_name: 'a.bin', mime: 'application/octet-stream',
});

describe('the answer of the call that fetches a file', () => {
  it('is here: the path, for the preview', async () => {
    expect(await startFetch(async () => ({ path: '/cache/a.bin', started: false }), false)).toEqual({ kind: 'here', path: '/cache/a.bin' });
  });

  it('started: the row tells the rest', async () => {
    expect(await startFetch(async () => ({ path: null, started: true }), true)).toEqual({ kind: 'started' });
    expect(await startFetch(async () => ({ path: null, started: true }), false)).toEqual({ kind: 'started' });
  });

  it('not started by the automatic path: the bubble asks about the server', async () => {
    expect(await startFetch(async () => ({ path: null, started: false }), false)).toEqual({ kind: 'not_started' });
  });

  it('refused: shown when asked for by hand, never a file still gone, never the automatic path', async () => {
    const refuse = (code: string) => async () => { throw new Error(code); };
    const refused = await startFetch(refuse('err.invalid: unknown message'), true);
    expect(refused.kind).toBe('refused');
    expect(await startFetch(refuse('err.gone'), true)).toEqual({ kind: 'quiet' });
    expect(await startFetch(refuse('err.invalid'), false)).toEqual({ kind: 'quiet' });
  });
});

describe('a download followed by its row', () => {
  it('is busy while its row is under way', () => {
    for (const s of ['queued', 'running', 'waiting_retry'] as const) expect(fetching(row(s)), s).toBe(true);
    for (const s of ['paused', 'failed', 'done', 'cancelled', 'gone'] as const) expect(fetching(row(s)), s).toBe(false);
    expect(fetching(row('running', null, 'up'))).toBe(false);
    expect(fetching(null)).toBe(false);
  });

  it('asked for by hand, says why it failed, once its row tells it', () => {
    const before = row('failed', 'err.network');
    // The earlier failure the row still shows is not this one's.
    expect(handOutcome(before, before)).toBeNull();
    expect(handOutcome(before, row('queued'))).toBeNull();
    expect(handOutcome(before, row('running'))).toBeNull();
    expect(handOutcome(before, row('failed', 'err.chunk_hash_mismatch'))).toBe('err.chunk_hash_mismatch');
    expect(handOutcome(null, row('failed'))).toBe('err.unknown');
  });

  it('ends with nothing to show when the file came, was paused, cancelled or is still gone', () => {
    for (const s of ['done', 'paused', 'cancelled', 'gone'] as const) expect(handOutcome(null, row(s)), s).toBe('');
    expect(handOutcome(null, row('failed', 'err.x', 'up'))).toBeNull();
    expect(handOutcome(null, null)).toBeNull();
  });
});
