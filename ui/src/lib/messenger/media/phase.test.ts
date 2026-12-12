// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import type { TransferStatus } from '../api';
import { bubblePhase } from './phase';

const theirs = { out: false, status: 'received', id: 'm1' };
const down = (status: TransferStatus) => ({ direction: 'down' as const, status });

describe('the phase of an attachment', () => {
  it('shows a download under way, also while it waits for its next attempt', () => {
    for (const status of ['queued', 'running', 'waiting_retry'] as const) {
      expect(bubblePhase(theirs, false, down(status)), status).toBe('downloading');
    }
    expect(bubblePhase(theirs, false, down('paused'))).toBe('download_paused');
    expect(bubblePhase(theirs, false, down('failed'))).toBe('download_failed');
    expect(bubblePhase(theirs, false, null)).toBe('remote');
    expect(bubblePhase(theirs, true, down('running'))).toBe('here');
  });

  it('follows the placeholder of an upload', () => {
    const mine = (status: string) => ({ out: true, status, id: 'local:1' });
    expect(bubblePhase(mine('uploading'), true, { direction: 'up', status: 'waiting_retry' })).toBe('uploading');
    expect(bubblePhase(mine('paused'), true, null)).toBe('upload_paused');
    expect(bubblePhase(mine('failed'), true, null)).toBe('upload_failed');
    expect(bubblePhase({ out: true, status: 'sent', id: 'e1' }, true, null)).toBe('here');
  });

  it('shows a file gone from the server calmly, unless it is here or a try is under way', () => {
    expect(bubblePhase(theirs, false, null, true)).toBe('gone');
    expect(bubblePhase(theirs, false, down('gone'), true)).toBe('gone');
    expect(bubblePhase(theirs, true, null, true)).toBe('here');
    for (const status of ['queued', 'running', 'waiting_retry'] as const) {
      expect(bubblePhase(theirs, false, down(status), true), status).toBe('downloading');
    }
    expect(bubblePhase({ out: true, status: 'uploading', id: 'local:1' }, false, null, true)).toBe('uploading');
    expect(bubblePhase(theirs, false, null, false)).toBe('remote');
  });
});
