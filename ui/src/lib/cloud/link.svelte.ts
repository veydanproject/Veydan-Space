// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Linking a device over the relays (internal/cloud-recovery.md §6): the new
// device shows a QR code and 8 words and waits; the old one takes them,
// both compare 4 words, and the account comes over after the lock's
// password. The commands are the module's (`cloud_link_*`); the relays,
// the keys and both wraps stay in Rust.

import { api, call, mockCommand } from '$lib/core/api';
import { registry } from '$lib/core/registry';
import { asCloudError, OFFLINE_CODES, VAULT_UNREACHABLE, type CloudError } from '$lib/cloud/api';

/** What the new device shows (`cloud_link_start`). */
export interface LinkStart {
  t_pub: string;
  words: string[];
  /** `veydan://link/<T>/<words>`: the content of the QR code. */
  uri: string;
  qr_svg: string;
  fingerprint: string[];
  expires_at: number;
}

/** What became of what this device sent to another one (`LinkPoll.sent`): its word that it took it, or none in time. */
export type SentState = 'waiting' | 'taken' | 'unanswered';

/** Where the link of the new device is (`cloud_link_poll`); `sent`: on the device that sent, what became of it. */
export interface LinkPoll {
  state: 'idle' | 'waiting' | 'received' | 'expired';
  expires_at: number | null;
  npub: string | null;
  sent?: SentState;
}

/** What the old device found behind the QR code or the words (`cloud_link_resolve`). */
export interface LinkTarget {
  t_pub: string;
  fingerprint: string[];
  expires_at: number;
}

/** The account went to the new device (`cloud_link_approve`). */
export interface LinkSent {
  t_pub: string;
  expires_at: number;
  /** What went: `account` (the app sends nothing else), or `confirm`. */
  purpose?: 'account' | 'confirm';
  /** The protection key of the account went with it. */
  pq_sent?: boolean;
  /** The other device showed a one-time key (an app of now); false: an app from before 5.3.0. */
  sealed?: boolean;
  /** The account has a protection key that did not go: the other device is left to be confirmed. */
  needs_confirm?: boolean;
}

/** The new device took the account over (`cloud_link_receive`). */
export interface LinkDone {
  npub: string;
  done_sent: boolean;
  vault_joined: boolean;
  /** The protection key of the account came and is this device's now. */
  pq_installed?: boolean;
  /** Why a key that came was not taken (`pq_generation_stale`, `pq_generation_conflict`, `pq_unsealed`, a failure here). */
  pq_refused?: string | null;
  /** The device is left to be confirmed: the account has a key under this generation, and this device does not hold it. */
  unconfirmed?: number | null;
  /** No key came and the servers did not say whether the account has one. */
  unconfirmed_unknown?: boolean;
}

/**
 * What the done page of the new device says (task 11 of the review of 2026-12-12): «confirmed» only when the protection
 * key is in place. A device that had the account already (`confirming`, the page «Подтвердите это устройство») is told
 * the key did not come (`key_missing`: the other device is itself to be confirmed, or runs an app from before 5.3.0) or
 * did not fit (`key_refused`: the other device holds an earlier key); with neither said, it is only signed in, as the
 * backend tells nothing of a key. A new device is signed in, and told when it is left to be confirmed
 * (`signed_in_unconfirmed`); servers that did not answer say nothing (S17).
 */
export type DoneOutcome = 'confirmed' | 'key_missing' | 'key_refused' | 'signed_in' | 'signed_in_unconfirmed';

/** The words of a key that came and that the record of the account disowns: the sender holds an earlier one. */
const KEY_REFUSED = ['pq_generation_stale', 'pq_generation_conflict'];

export function doneOutcome(done: LinkDone, confirming: boolean): DoneOutcome {
  if (done.pq_installed) return confirming ? 'confirmed' : 'signed_in';
  const left = done.unconfirmed != null || !!done.pq_refused;
  if (!confirming) return left ? 'signed_in_unconfirmed' : 'signed_in';
  if (done.pq_refused && KEY_REFUSED.includes(done.pq_refused)) return 'key_refused';
  return left || done.unconfirmed_unknown ? 'key_missing' : 'signed_in';
}

/**
 * What the sending device says of the protection key (task 11): it went (`with_key`); it did not, because this device
 * is itself to be confirmed (`no_key_here`: the other device is of now and showed its one-time key) or because the
 * other one runs an app from before 5.3.0 (`no_key_old`); or the account has none (`plain`).
 */
export type SentOutcome = 'with_key' | 'no_key_here' | 'no_key_old' | 'plain';

export function sentOutcome(sent: LinkSent | null): SentOutcome {
  if (!sent) return 'plain';
  if (sent.pq_sent) return 'with_key';
  if (sent.needs_confirm) return sent.sealed ? 'no_key_here' : 'no_key_old';
  return 'plain';
}

export const linkApi = {
  start: () => call<LinkStart>('cloud_link_start'),
  poll: () => call<LinkPoll>('cloud_link_poll'),
  receive: (password: string | null, withoutVault = false) =>
    call<LinkDone>('cloud_link_receive', { password, withoutVault }),
  resolve: (input: string) => call<LinkTarget>('cloud_link_resolve', { input }),
  approve: (password: string | null) => call<LinkSent>('cloud_link_approve', { password }),
  cancel: () => call<void>('cloud_link_cancel'),
};

// In a plain browser there are no relays: nothing is linked.
mockCommand('cloud_link_poll', { state: 'idle', expires_at: null, npub: null } satisfies LinkPoll);

/** The words of the errors a link shows, by the code of the error. */
export type LinkErrorKey =
  | 'cloud_link_err_no_relay'
  | 'cloud_link_err_expired'
  | 'cloud_link_err_not_found'
  | 'cloud_link_err_code'
  | 'cloud_link_err_wrong_password'
  | 'cloud_link_err_locked'
  | 'cloud_link_err_identity_exists'
  | 'cloud_link_err_own_servers'
  | 'cloud_link_err_stopped'
  | 'cloud_link_err_update_needed'
  | 'cloud_link_err_kind'
  | 'cloud_link_err_other_account'
  | 'cloud_link_err_forged'
  | 'cloud_link_err_unsealed'
  | 'cloud_link_err_needs_confirm'
  | 'cloud_link_err_pq_off'
  | 'cloud_link_key_refused_text'
  | 'cloud_vault_unreachable'
  | 'cloud_restore_not_clean'
  | 'cloud_err_storage';

const ERROR_KEYS: Record<string, LinkErrorKey> = {
  no_relay: 'cloud_link_err_no_relay',
  link_expired: 'cloud_link_err_expired',
  link_not_found: 'cloud_link_err_not_found',
  link_code: 'cloud_link_err_code',
  wrong_password: 'cloud_link_err_wrong_password',
  locked: 'cloud_link_err_locked',
  identity_exists: 'cloud_link_err_identity_exists',
  no_host: 'cloud_link_err_own_servers',
  messenger_stopped: 'cloud_link_err_stopped',
  // What the device link answers when what came is not what this device waits for (crates/cloud/src/link.rs `link_code`).
  link_update_needed: 'cloud_link_err_update_needed',
  link_kind: 'cloud_link_err_kind',
  link_other_account: 'cloud_link_err_other_account',
  link_code_forged: 'cloud_link_err_forged',
  pq_unsealed: 'cloud_link_err_unsealed',
  // A confirmation this device cannot give (`cloud_link_approve`), and a key the other one refused (crates/cloud/src/link.rs).
  pq_needs_confirm: 'cloud_link_err_needs_confirm',
  pq_off: 'cloud_link_err_pq_off',
  pq_generation_stale: 'cloud_link_key_refused_text',
  pq_generation_conflict: 'cloud_link_key_refused_text',
  [VAULT_UNREACHABLE]: 'cloud_vault_unreachable',
  not_clean: 'cloud_restore_not_clean',
  storage: 'cloud_err_storage',
};

/** The refusals of the vault a link brings: the account can still come without it. */
const VAULT_REFUSALS = [VAULT_UNREACHABLE, 'not_clean'];

/** The key of the text for an error, or null: then its own message is shown. */
export function linkErrorKey(error: CloudError | null): LinkErrorKey | null {
  return error ? (ERROR_KEYS[error.code] ?? null) : null;
}

/**
 * The refusals of a start that a new code does not cure (task 10 of the review of 2026-12-12): the user's own servers
 * (`no_host`: linking goes over the servers of Veydan only), no messenger, a product that cannot link. «New code» is
 * not offered for them.
 */
const NO_CURE = ['no_host', 'messenger_stopped', 'not_supported'];

export function newCodeHelps(error: CloudError | null): boolean {
  return !error || !NO_CURE.includes(error.code);
}

/**
 * Where «Back» of a page leads (task 17): the page the person came from in the app, else `fallback` (the page was
 * opened directly, or came after a reload). The page itself and anything of another origin are no way back.
 */
export function cameFrom(from: URL | null | undefined, here: string, fallback: string): string {
  if (!from || from.pathname === here) return fallback;
  if (typeof location !== 'undefined' && from.origin !== location.origin) return fallback;
  return `${from.pathname}${from.search}${from.hash}`;
}

/** Minutes and seconds left until `expiresAt`, as `m:ss`. */
export function timeLeft(expiresAt: number, nowSecs: number): string {
  const left = Math.max(0, Math.floor(expiresAt - nowSecs));
  return `${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
}

/** The phases of the new device. */
export type NewPhase = 'idle' | 'starting' | 'waiting' | 'received' | 'expired' | 'signing_in' | 'done' | 'failed';

/** The new device: «Войти с другого устройства». */
export class NewDeviceLink {
  phase = $state<NewPhase>('idle');
  shown = $state<LinkStart | null>(null);
  done = $state<LinkDone | null>(null);
  error = $state<CloudError | null>(null);
  /** The account came and the lock of this device wants its password. */
  needsPassword = $state(false);
  /** The storage the other device uses is out of reach, or this device has a lock or a storage of its own: going on without it is offered. */
  vaultAway = $state(false);
  /**
   * Veydan Cloud was not reached while the account was taken (QA 2026-12-10, F5): nothing is gone, the same
   * link goes again once the device is online — not a new code, not «without the storage».
   */
  offline = $state(false);
  /**
   * A take failed and this device still holds what came (`cloud_link_poll` says `received`): the same link goes
   * again — never only a new code, which would end it and leave the other device waiting (QA 2026-12-10, N1).
   */
  held = $state(false);
  /** The take under way (`receive`), for a page that comes back while it runs. */
  private running: Promise<void> | null = null;

  /** A new code: the earlier one of this device ends. */
  async begin(): Promise<void> {
    this.phase = 'starting';
    this.error = null;
    this.done = null;
    this.needsPassword = false;
    this.vaultAway = false;
    this.offline = false;
    this.held = false;
    try {
      this.shown = await linkApi.start();
      this.phase = 'waiting';
    } catch (e) {
      this.shown = null;
      this.error = asCloudError(e);
      this.phase = 'failed';
    }
  }

  /** One look at the link; once the account came, it is taken over. */
  async poll(): Promise<void> {
    if (this.phase !== 'waiting') return;
    try {
      const poll = await linkApi.poll();
      if (poll.state === 'expired') this.phase = 'expired';
      else if (poll.state === 'idle') this.phase = 'idle';
      else if (poll.state === 'received') {
        this.phase = 'received';
        await this.receive(null);
      }
    } catch (e) {
      this.error = asCloudError(e);
    }
  }

  /**
   * The page of the link opens without a link of its own (QA 2026-12-10, N1). What this device holds already —
   * an account or a confirmation that came and was not taken, while the page that showed the code went with
   * the app's page — is taken now: a new code would end it, and the other device would wait for a word that
   * never comes. Only otherwise a new code.
   */
  async open(): Promise<void> {
    let state: LinkPoll['state'] | null = null;
    try {
      state = (await linkApi.poll()).state;
    } catch {
      // Not known: a new code, as before.
    }
    if (state === 'received') {
      this.phase = 'received';
      await this.receive(null);
    } else {
      await this.begin();
    }
  }

  /**
   * The page comes back after the gate of the lock (N1). The vault that came brought the lock of the account,
   * which closed this device in the middle of the take, and the gate asked its password and opened it: the
   * password this link would ask is given. A take under way is waited for; one that stopped at the lock goes
   * again at once, and the device is in — or confirmed — with what it received, the other device told.
   */
  async resume(): Promise<void> {
    if (this.running) await this.running;
    if (this.phase === 'received' && this.needsPassword) await this.receive(null);
  }

  /**
   * The account taken over, with the storage of the other device set up
   * here; a closed lock asks for its password and a storage out of reach
   * offers to go on without it (`withoutVault`): both keep the link.
   */
  receive(password: string | null, withoutVault = false): Promise<void> {
    const run = this.take(password, withoutVault);
    this.running = run;
    void run.finally(() => {
      if (this.running === run) this.running = null;
    });
    return run;
  }

  private async take(password: string | null, withoutVault: boolean): Promise<void> {
    this.phase = 'signing_in';
    this.error = null;
    this.vaultAway = false;
    this.offline = false;
    this.held = false;
    try {
      this.done = await linkApi.receive(password, withoutVault);
      this.shown = null;
      this.needsPassword = false;
      this.phase = 'done';
    } catch (e) {
      const error = asCloudError(e);
      if (error.code === 'locked' || error.code === 'wrong_password') {
        this.needsPassword = true;
        // No password asked yet: the field is the news, not an error.
        this.error = password === null ? null : error;
      } else {
        this.vaultAway = VAULT_REFUSALS.includes(error.code);
        this.offline = OFFLINE_CODES.includes(error.code);
        this.held = await stillHeld();
        this.error = error;
      }
      this.phase = 'received';
    }
  }

  async cancel(): Promise<void> {
    try {
      await linkApi.cancel();
    } catch {
      // The code expires on the relays by itself.
    }
    this.shown = null;
    this.needsPassword = false;
    this.vaultAway = false;
    this.offline = false;
    this.held = false;
    this.error = null;
    this.phase = 'idle';
  }
}

/** Whether this device still holds what came over a link, to be taken again. */
async function stillHeld(): Promise<boolean> {
  try {
    return (await linkApi.poll()).state === 'received';
  } catch {
    return false;
  }
}

/** The phases in which a link of the new device is under way: the page that goes in one of them keeps it for the gate of the lock. */
const UNDER_WAY: readonly NewPhase[] = ['starting', 'waiting', 'received', 'signing_in'];

/**
 * The link of this device while the gate of the lock has its page away. The account that comes brings its lock,
 * which closes this device in the middle of the link (as in a restore, QA 2026-12-10, F13), and the gate takes the
 * page away: the page that comes back after the unlock goes on with the same link, and the link is not ended
 * because the page went.
 */
let kept: NewDeviceLink | null = null;

/** What the page of the link shows above it: a sign-in of a new device, or the confirmation of a device already signed in. */
export const linkScreen = $state({ confirming: false });

/** The link of the page: the one kept for it across the gate of the lock (`resumed`), or a new one. */
export function linkOfPage(): { link: NewDeviceLink; resumed: boolean } {
  const link = kept;
  kept = null;
  return link ? { link, resumed: true } : { link: new NewDeviceLink(), resumed: false };
}

/**
 * The page of the link goes. Taken away where it stands — by the gate of the lock, or by anything else that builds
 * the page again — with a link under way: kept for the page that comes back (`inPlace`: not left by a navigation of
 * the person; QA 2026-12-10, N1: a page built again had started a new code over the account that came). A link that
 * is done is kept the same way: the page that comes back says the device is in or confirmed, never a new code (round
 * 3, N1b: the app locked on that page, and the unlock built it again with a session of its own). Left by the person:
 * a link not done ends — the code goes from the relays, T is wiped.
 */
export function leavePage(link: NewDeviceLink, inPlace: boolean): void {
  if (inPlace && (UNDER_WAY.includes(link.phase) || link.phase === 'done')) {
    kept = link;
    return;
  }
  if (link.phase !== 'done') void link.cancel();
}

/**
 * «Open the chats» after a link: the page starts anew (the messenger reads its identity then) in place of the page
 * of the link in the history, so «Back» does not open the link again with a new code (QA 2026-12-10, F3).
 */
export function openChatsAfterLink(at: Pick<Location, 'replace'> = window.location): void {
  at.replace('/messenger');
}

/** The modules whose data a storage carries; a product without them (Chat) has nothing that waits for one. */
const STORED: readonly string[] = ['notes', 'pass'];

/**
 * Whether the done page of a link or a restore says that notes and passwords wait for the storage: only in a
 * product that has them, when the vault did not come with the account and this device is not bound to one already
 * (QA 2026-12-10, D5: Chat said it, with neither and bound).
 */
export async function storageWaits(vaultJoined: boolean, has: (id: string) => boolean = (id) => registry.has(id)): Promise<boolean> {
  if (vaultJoined || !STORED.some(has)) return false;
  try {
    return !(await api.sync.status()).joined;
  } catch {
    return true;
  }
}

/** The phases of the old device. */
export type OldPhase = 'input' | 'resolving' | 'compare' | 'sending' | 'sent' | 'mismatch';

/**
 * How long the sending device waits for the other one's word before it says the other did not answer: the minute
 * its screen promises, and a minute more for a slow storage or a lock to open there (QA 2026-12-10, D8). The
 * backend says `unanswered` only when the wrap ends, up to ten minutes after it went.
 */
export const ANSWER_WAIT_MS = 120_000;

/** The old device: «Добавить устройство». */
export class OldDeviceLink {
  phase = $state<OldPhase>('input');
  target = $state<LinkTarget | null>(null);
  error = $state<CloudError | null>(null);
  /**
   * What became of what was sent (QA 2026-12-10, D8): the other device is said to be in only on its word
   * (`taken`); a device closed in the middle of the link gives none, and the wrap ends `unanswered`.
   */
  sent = $state<SentState>('waiting');
  /** What went, as the backend answered (`cloud_link_approve`): whether the protection key went with it. */
  sentAs = $state<LinkSent | null>(null);
  /** When it went (`Date.now()`): the screen's own clock of the wait. */
  private sentAt = 0;
  /** The backend said its last word of it (`taken`, or `unanswered` when the wrap ended): nothing more to ask. */
  private settled = false;

  /** The QR code or the 8 words lead to the new device. */
  async resolve(input: string): Promise<void> {
    this.error = null;
    this.sentAs = null;
    if (!input.trim()) {
      this.error = { code: 'link_code', message: 'empty', request_id: null };
      return;
    }
    this.phase = 'resolving';
    try {
      this.target = await linkApi.resolve(input);
      this.phase = 'compare';
    } catch (e) {
      this.error = asCloudError(e);
      this.phase = 'input';
    }
  }

  /** «Совпадает»: the account goes after the lock's password. */
  async approve(password: string | null): Promise<void> {
    this.error = null;
    this.phase = 'sending';
    try {
      this.sentAs = await linkApi.approve(password);
      this.sent = 'waiting';
      this.sentAt = Date.now();
      this.settled = false;
      this.phase = 'sent';
    } catch (e) {
      this.error = asCloudError(e);
      this.phase = 'compare';
    }
  }

  /**
   * One look at what became of what was sent, until the backend says its last word. No word within
   * `ANSWER_WAIT_MS`: the other device is said not to have answered (D8: the screen waited past three minutes
   * for the end of the wrap) — and is still listened for, so a late word shows it took it.
   */
  async watch(): Promise<void> {
    if (this.phase !== 'sent' || this.settled) return;
    try {
      const poll = await linkApi.poll();
      if (this.phase !== 'sent') return;
      if (poll.sent === 'taken' || poll.sent === 'unanswered') {
        this.sent = poll.sent;
        this.settled = true;
        return;
      }
    } catch {
      // Asked again at the next look.
    }
    if (this.sent === 'waiting' && Date.now() - this.sentAt >= ANSWER_WAIT_MS) this.sent = 'unanswered';
  }

  /** «Не совпадает»: nothing goes, the link ends. */
  async mismatch(): Promise<void> {
    await this.end();
    this.phase = 'mismatch';
  }

  /**
   * Back to the field of the words. Once the account went, the wrap stays
   * on the relays until the new device says it is in or ten minutes pass:
   * «Назад» is not «Не совпадает».
   */
  async reset(): Promise<void> {
    if (this.phase === 'sent') {
      this.target = null;
      this.error = null;
      this.sent = 'waiting';
      this.sentAs = null;
      this.settled = false;
    } else {
      await this.end();
    }
    this.phase = 'input';
  }

  private async end(): Promise<void> {
    try {
      await linkApi.cancel();
    } catch {
      // Nothing was sent, or the wrap expires by itself.
    }
    this.target = null;
    this.error = null;
  }
}
