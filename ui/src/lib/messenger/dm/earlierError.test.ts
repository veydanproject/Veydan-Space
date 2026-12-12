// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { withoutEarlierError } from './earlierError';

describe('the line of a failed ask for earlier messages', () => {
  it('goes when it is the whole error', () => expect(withoutEarlierError('No connection', 'No connection')).toBe(''));
  it('goes from a joined error and leaves the rest', () => expect(withoutEarlierError('Refused\nNo connection', 'No connection')).toBe('Refused'));
  it('leaves an error of another kind', () => expect(withoutEarlierError('Not sent', 'No connection')).toBe('Not sent'));
  it('leaves everything when nothing of the ask is known', () => expect(withoutEarlierError('Not sent', '')).toBe('Not sent'));
});
