// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Refusals of the group module arrive as stable codes (`group_…`).

import { groupErrorCode, messengerError, messengerErrorCode } from '../api';
import { pqRefusal } from '../pq/codes';

type Translate = (key: string, params?: Record<string, string>) => string;

const KNOWN = new Set([
  'group_not_permitted', 'group_not_member', 'group_muted', 'group_unknown', 'group_already_member', 'group_target_banned',
  'group_author_banned', 'group_stale_link', 'group_no_key', 'group_key_stale', 'group_no_relay', 'group_full', 'group_leave_first',
  'group_invite_expired', 'group_invite_answered', 'group_invite_unknown', 'group_request_unknown', 'group_disbanded',
  'group_target_not_member', 'group_invalid', 'group_wrong_kind', 'group_closed', 'group_muted_until', 'group_banned',
  // An admission whose welcome would not fit its wrap (the approval of a request, the acceptance of an invitation).
  'group_welcome_too_long',
]);

/** Refusals said by the text of a group's state: one message, one key. */
const STATE: Record<string, string> = { group_author_banned: 'msg_group_state_banned', group_stale_link: 'msg_group_state_stale_link' };

/** Text for a refusal of the group module; `null` when the error is not one. */
export function groupRefusal(e: unknown, tr: Translate): string | null {
  // The post-quantum protection: the relays have not said whether a key is there (the invitation, the approval, the request).
  const pq = pqRefusal(e, tr);
  if (pq) return pq;
  const code = groupErrorCode(e);
  if (!code) return null;
  return tr(STATE[code] ?? (KNOWN.has(code) ? `msg_err_${code}` : 'msg_err_group_other'), { code });
}

export function groupError(e: unknown, tr: Translate): string {
  // The group lives on a server this device has not, and its link carries no card of it.
  if (/\bserver_unknown\b/.test(messengerError(e))) return tr('msg_srv_group_unknown');
  return groupRefusal(e, tr) ?? messengerError(e);
}

/**
 * A refusal of the moderation of a group: its own codes, and the one of a
 * part this build of the core does not do yet (`not_implemented`).
 */
export function moderationError(e: unknown, tr: Translate): string {
  if (messengerErrorCode(e) === 'not_implemented' || /\bnot_implemented\b/.test(messengerError(e))) return tr('msg_err_not_implemented');
  return groupError(e, tr);
}
