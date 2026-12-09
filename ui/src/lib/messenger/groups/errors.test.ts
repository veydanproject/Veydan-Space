// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import { describe, expect, it } from 'vitest';
import { groupError, groupRefusal, moderationError } from './errors';

const tr = (key: string) => key;

describe('a refusal of the moderation of a group', () => {
  it('names the part this build of the core does not do yet, as a code or in the text', () => {
    expect(moderationError({ code: 'not_implemented', message: 'not_implemented' }, tr)).toBe('msg_err_not_implemented');
    expect(moderationError('not_implemented: group_mod', tr)).toBe('msg_err_not_implemented');
  });

  it('is otherwise a refusal of the group module, or the text as it came', () => {
    expect(moderationError({ code: 'group_not_permitted', message: 'group_not_permitted' }, tr)).toBe('msg_err_group_not_permitted');
    expect(moderationError({ code: 'group_muted_until', message: 'group_muted_until' }, tr)).toBe('msg_err_group_muted_until');
    expect(moderationError(new Error('the relay is away'), tr)).toBe('the relay is away');
  });
});

describe('the refusals of the post-quantum protection in a group', () => {
  it('words the admission whose welcome would not fit its wrap', () => {
    expect(groupError({ code: 'other', message: 'group_welcome_too_long' }, tr)).toBe('msg_err_group_welcome_too_long');
  });

  it('words the refusals of an invitation, an approval and a request to join: the relays have not said yet', () => {
    expect(groupError({ code: 'other', message: 'pq_peer_key_unknown' }, tr)).toBe('msg_pq_err_pq_peer_key_unknown');
    expect(groupError({ code: 'other', message: 'pq_own_key_unknown' }, tr)).toBe('msg_pq_err_pq_own_key_unknown');
    expect(groupRefusal('pq_needs_confirm', tr)).toBe('msg_pq_err_pq_needs_confirm');
  });
});
