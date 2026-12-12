// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The refusals of the post-quantum protection of an account (internal/pq-plan.md, task 2е,
// rows 24, 61), as stable words inside the text of an error: each has one sentence in the
// dictionary (`msg_pq_err_<word>`), and a screen never shows the word itself.

/** The words, in the order the dictionary keeps them. */
export const PQ_CODES = [
  // A wrap that would go to a person whose key the relays have not answered for (D4, D35 (а)).
  'pq_peer_key_unknown',
  'pq_own_key_unknown',
  // The flows of the account (messenger_pq_*).
  'pq_needs_confirm',
  'pq_relays_unreachable',
  'pq_unreadable',
  'pq_off',
  'pq_reset_unconfirmed',
  'pq_backup_other_account',
  'pq_backup_no_secret',
  'pq_backup_secret_failed',
  // A key backup said to be kept no longer carries what this device holds (the key changed since it was made).
  'pq_backup_stale',
  'pq_generation_stale',
  'pq_generation_conflict',
  // The secret brought is another one than the device's, and the device's stands: nothing was taken.
  'pq_generation_yields',
  'pq_exists',
  'pq_relay_silent',
  // The 12 words are issued or reissued while the servers have not yet confirmed this device's key (a few seconds).
  'pq_unsettled',
  // The key of a group that would go in a wrap without the layer.
  'group_key_wrap_classical',
  // The device link ends in the module Cloud (its pages word `link_*` and `pq_unsealed`); the words of the escrow
  // that `cloud_recovery_take_secret` answers for a confirming are worded here.
  'escrow_other_account',
  'escrow_no_secret',
  // The check of a safety code (internal/pq-plan.md 7а): another code (or a key came while the person compared), no code
  // (a key of the pair missing), a device not ready (my side of the code would be a record I do not hold).
  'pq_code_mismatch',
  'pq_no_code',
  'pq_device_not_ready',
] as const;

export type PqCode = (typeof PQ_CODES)[number];

/** The refusals of a message, a request or a command that wait for a word of the relays: the text stays, nothing goes by itself. */
export const PQ_WAITS: ReadonlySet<string> = new Set(['pq_peer_key_unknown', 'pq_own_key_unknown']);

const PATTERN = new RegExp(`\\b(${PQ_CODES.join('|')})\\b`);

/** The text of anything thrown: an error of a command is `{ code, message }`. */
function textOf(e: unknown): string {
  if (e != null && typeof e === 'object' && 'message' in e) return String((e as { message: unknown }).message ?? '');
  return typeof e === 'string' ? e : e instanceof Error ? e.message : String(e ?? '');
}

/** The word of the protection inside an error, or null. The words of a channel (`channel_x: pq_peer_key_unknown`) are found too. */
export function pqCode(e: unknown): PqCode | null {
  // The commands of the module Cloud answer `{ code, message }` with the word as the code.
  const own = e != null && typeof e === 'object' && 'code' in e ? String((e as { code: unknown }).code) : '';
  const m = PATTERN.exec(own) ?? PATTERN.exec(textOf(e));
  return m ? (m[1] as PqCode) : null;
}

/** Whether the refusal is one that a word of the relays lifts (`pq.peer_word`). */
export function pqWaits(e: unknown): boolean {
  const code = pqCode(e);
  return code !== null && PQ_WAITS.has(code);
}

/** The key of the sentence of a word. */
export const pqKey = (code: PqCode) => `msg_pq_err_${code}` as const;

/** The sentence for a refusal of the protection; `null` when the error is not one. */
export function pqRefusal(e: unknown, tr: (key: string, params?: Record<string, string>) => string): string | null {
  const code = pqCode(e);
  if (!code) return null;
  // A silent server is named when the refusal names it.
  if (code === 'pq_relay_silent') {
    const names = silentRelays(e);
    if (names.length) return tr('msg_pq_err_pq_relay_silent_named', { names: names.join(', ') });
  }
  return tr(pqKey(code));
}

/** The code a Cloud command answers with (`{ code, message }`), or the empty string. */
function codeOf(e: unknown): string {
  return e != null && typeof e === 'object' && 'code' in e ? String((e as { code: unknown }).code) : '';
}

/**
 * Whether the error is the stable word `word`: as its code, or as the whole text of an `other` (the refusals of the
 * messenger: `{ code: 'other', message: '<word>' }`), or as a word given alone.
 */
function said(e: unknown, word: string): boolean {
  return codeOf(e) === word || textOf(e) === word;
}

/**
 * The sentence of a key backup that was not opened, or null: a wrong password (`backup_wrong_password`) or a string
 * that is no backup (`backup_not_backup`), the codes every command that opens a backup answers (the imports,
 * `messenger_pq_take_backup`).
 */
export function backupRefusal(e: unknown, tr: (key: string) => string): string | null {
  if (said(e, 'backup_wrong_password')) return tr('msg_pq_err_wrong_backup');
  if (said(e, 'backup_not_backup')) return tr('msg_pq_err_not_backup');
  return null;
}

/**
 * The refusals of the way to Veydan Cloud the 12 words go over (`cloud_recovery_take_secret`; task 22 of the review of
 * 2026-12-12), each with a sentence that offers the same try again: no network on the way (`transport`), no host of it
 * known here or one that failed (`no_host`, `internal`), too many tries (`rate_limited`), a clock the server does not
 * take (`auth_expired`). Nothing was taken. By the code alone: the commands of the messenger answer none of these.
 */
export const PQ_NETWORK: Readonly<Record<string, string>> = {
  transport: 'msg_pq_err_offline',
  no_host: 'msg_pq_err_no_host',
  internal: 'msg_pq_err_no_host',
  rate_limited: 'msg_pq_err_rate_limited',
  auth_expired: 'msg_pq_err_clock',
};

/**
 * A sentence for anything that went wrong in the flows of the protection (a key backup or the 12 words
 * taken, a line made, the key made again): the words of the protection first, then the words of the way
 * to Veydan Cloud, of the escrow and of the backup the commands answer, and a generic sentence for the
 * rest. The raw text of an error is never the answer: `messenger_stopped`, an unknown command and the
 * English of Rust all end in a sentence.
 */
export function pqFlowRefusal(e: unknown, tr: (key: string) => string): string {
  const pq = pqRefusal(e, tr);
  if (pq) return pq;
  const code = codeOf(e);
  const text = textOf(e);
  if (Object.hasOwn(PQ_NETWORK, code)) return tr(PQ_NETWORK[code]);
  if (code === 'bad_words') return tr('msg_pq_words_bad');
  if (code === 'not_found') return tr('msg_pq_words_not_found');
  if (code === 'escrow_invalid') return tr('msg_pq_words_invalid');
  if (code === 'identity_other_account' || text.includes('identity_other_account')) return tr('msg_pq_err_pq_backup_other_account');
  return backupRefusal(e, tr) ?? tr('msg_pq_err_generic');
}

/**
 * The sentence for a refusal of the reset of the key. `pq_reset_store_pin` is the store that cannot read what this
 * device holds while a replaced key of the vault waits for the earlier PIN: nothing was written (internal/pq-plan.md
 * rows 108, 109). Anything else — a failure of the database (`db`) among it — is a refusal of the flows.
 */
export function pqResetRefusal(e: unknown, tr: (key: string) => string): string {
  if (said(e, 'pq_reset_store_pin')) return tr('msg_pq_reset_pin');
  return pqFlowRefusal(e, tr);
}

/** The addresses of the servers a `pq_relay_silent` refusal names, or none. */
export function silentRelays(e: unknown): string[] {
  const m = /the home relays (.+?) did not answer/.exec(textOf(e));
  if (!m) return [];
  return m[1].split(',').map((x) => x.trim().replace(/^wss?:\/\//, '').replace(/\/$/, '')).filter(Boolean);
}
