// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Social Recovery on the screens (internal/cloud-recovery.md §8, §11): the
// trusted people of the owner and their health, «Помочь другу» of a
// trusted person, «Через доверенных людей» of a clean install, and the
// alerts from the cards of the bot. The shares, the keys and the relays
// stay in Rust (`cloud_trustees_*`, `cloud_help_*`, `cloud_recover_*`,
// `cloud_recovery_*`).

import { toast } from '$lib/core/ui/toast.svelte';
import type { TranslationKey } from '$lib/core/i18n';
import {
  asCloudError,
  ALERTS_EVENT,
  IDLE_REQUEST,
  NO_TRUSTEES,
  socialApi,
  TRUSTEES_EVENT,
  type CloudAlert,
  type CloudCancelled,
  type CloudContact,
  type CloudError,
  type CloudHelpView,
  type CloudLockSecret,
  type CloudRecovered,
  type CloudRequestPhase,
  type CloudRequestView,
  type CloudRestoreSecret,
  type CloudStaleReason,
  type CloudTrustee,
  type CloudTrusteeHealth,
  type CloudTrustees,
  type CloudUnlocked,
} from '$lib/cloud/api';

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** The bounds of the picker (cloud-recovery.md §8.1). */
export const MIN_PEOPLE = 3;
export const MAX_PEOPLE = 7;
export const DEFAULT_K = 3;

/** The key of the text of a health (§8.3). */
export function healthKey(health: CloudTrusteeHealth): `cloud_trustee_${CloudTrusteeHealth}` {
  return `cloud_trustee_${health}`;
}

/** Whole days between `then` and `now`, never negative. */
export function daysBetween(then: number, now: number): number {
  return Math.max(0, Math.floor((now - then) / 86_400));
}

/** The text for an error of this module, by its code; null: its own message. */
export type SocialErrorKey =
  | 'cloud_social_err_trustees_count'
  | 'cloud_social_err_threshold'
  | 'cloud_social_err_not_approved'
  | 'cloud_social_err_rk_not_issued'
  | 'cloud_social_err_not_set_up'
  | 'cloud_social_err_shares_not_acked'
  | 'cloud_social_err_trustee_needs_update'
  | 'cloud_w_recovery_reissue_first'
  | 'cloud_help_err_bad_npub'
  | 'cloud_help_err_no_share'
  | 'cloud_help_err_no_request'
  | 'cloud_help_err_code_mismatch'
  | 'cloud_help_err_confirm_required'
  | 'cloud_help_err_request_closed'
  | 'cloud_recover_err_not_configured'
  | 'cloud_recover_err_request_open'
  | 'cloud_recover_err_frozen'
  | 'cloud_recover_err_not_collected'
  | 'cloud_recover_err_expired'
  | 'cloud_recover_err_not_this_account'
  | 'cloud_recover_err_not_this_lock'
  | 'cloud_err_rate_limited'
  | 'cloud_err_no_host'
  | 'cloud_err_locked'
  | 'cloud_err_messenger_stopped'
  | 'cloud_link_err_no_relay';

const ERROR_KEYS: Record<string, SocialErrorKey> = {
  trustees_count: 'cloud_social_err_trustees_count',
  threshold: 'cloud_social_err_threshold',
  not_approved: 'cloud_social_err_not_approved',
  rk_not_issued: 'cloud_social_err_rk_not_issued',
  not_set_up: 'cloud_social_err_not_set_up',
  shares_not_acked: 'cloud_social_err_shares_not_acked',
  trustee_needs_update: 'cloud_social_err_trustee_needs_update',
  recovery_reissue_first: 'cloud_w_recovery_reissue_first',
  bad_npub: 'cloud_help_err_bad_npub',
  no_share: 'cloud_help_err_no_share',
  no_request: 'cloud_help_err_no_request',
  code_mismatch: 'cloud_help_err_code_mismatch',
  confirm_required: 'cloud_help_err_confirm_required',
  request_closed: 'cloud_help_err_request_closed',
  not_configured: 'cloud_recover_err_not_configured',
  request_open: 'cloud_recover_err_request_open',
  frozen: 'cloud_recover_err_frozen',
  not_collected: 'cloud_recover_err_not_collected',
  request_expired: 'cloud_recover_err_expired',
  not_this_account: 'cloud_recover_err_not_this_account',
  not_this_lock: 'cloud_recover_err_not_this_lock',
  rate_limited: 'cloud_err_rate_limited',
  no_host: 'cloud_err_no_host',
  locked: 'cloud_err_locked',
  messenger_stopped: 'cloud_err_messenger_stopped',
  no_relay: 'cloud_link_err_no_relay',
};

export function socialErrorKey(error: CloudError | null): SocialErrorKey | null {
  return error ? (ERROR_KEYS[error.code] ?? null) : null;
}

/** `npub` and `code` of `/cloud/help?npub=…&code=…`, as the card of a link opens it. */
export function helpInputOf(search: string): string {
  const q = new URLSearchParams(search);
  const npub = q.get('npub')?.trim() ?? '';
  const code = q.get('code')?.trim() ?? '';
  if (!npub) return '';
  return code ? `veydan://recover/${npub}?c=${code}` : npub;
}

/** `npub1…` shortened for a line: the first 12 and the last 4 characters. */
export function shortKey(key: string): string {
  return key.length > 20 ? `${key.slice(0, 12)}…${key.slice(-4)}` : key;
}

/**
 * The names of the people the picker cannot add yet (variant A of row 262 of the pq plan, 2026-12-12): the account
 * has the protection and the relays answered that they have no key record (`cloud_trustees_need_update`). In the
 * order of the picker; a contact without a name by its key, shortened.
 */
export function needUpdateNames(approved: CloudContact[], named: string[]): string[] {
  return approved.filter((c) => named.includes(c.pubkey)).map((c) => c.name.trim() || shortKey(c.pubkey));
}

/** The mark of a row of the picker: «Нужно обновить приложение» for a person named so, none for the rest. */
export function pickMark(named: string[], pubkey: string): 'cloud_trustee_needs_update' | null {
  return named.includes(pubkey) ? 'cloud_trustee_needs_update' : null;
}

// ── «Доверенные люди» ────────────────────────────────────────────────────

export class TrusteesStore {
  status = $state<CloudTrustees>(NO_TRUSTEES);
  approved = $state<CloudContact[]>([]);
  busy = $state(false);
  error = $state<CloudError | null>(null);
  /** The chosen keys of the picker. */
  chosen = $state<string[]>([]);
  /**
   * The keys the picker cannot add yet (`trustee_needs_update`, variant A): asked when a person is chosen, when the
   * picker starts from the set and after a refusal; never chosen while named, and choosing them again asks again.
   */
  needUpdate = $state<string[]>([]);
  k = $state(DEFAULT_K);
  private unlisten: (() => void)[] = [];

  async load(): Promise<void> {
    try {
      [this.status, this.approved] = await Promise.all([socialApi.trustees(), socialApi.approved()]);
      if (!this.status.stale) forgetStaleTold();
      this.error = null;
    } catch (e) {
      this.error = asCloudError(e);
    }
  }

  /** Whether the picker may send: 3 to 7 people, 2 ≤ k ≤ n. */
  get ready(): boolean {
    const n = this.chosen.length;
    return n >= MIN_PEOPLE && n <= MAX_PEOPLE && this.k >= 2 && this.k <= n;
  }

  toggle(pubkey: string): void {
    if (this.chosen.includes(pubkey)) this.chosen = this.chosen.filter((p) => p !== pubkey);
    else if (this.chosen.length < MAX_PEOPLE) {
      this.chosen = [...this.chosen, pubkey];
      void this.askUpdate([pubkey]);
    }
    this.fitK();
  }

  private fitK(): void {
    if (this.k > this.chosen.length) this.k = Math.max(2, this.chosen.length);
  }

  /**
   * Asks Rust which of `keys` cannot be added yet: those are named (their mark and the sentence) and taken out of
   * the chosen. An answer that did not come names nobody: a key not known yet is no reason to refuse.
   */
  async askUpdate(keys: string[]): Promise<void> {
    if (keys.length === 0) return;
    let named: string[];
    try {
      named = await socialApi.needUpdate(keys);
    } catch {
      return;
    }
    this.needUpdate = [...this.needUpdate.filter((p) => !keys.includes(p)), ...named.filter((p) => keys.includes(p))];
    if (this.chosen.some((p) => named.includes(p))) {
      this.chosen = this.chosen.filter((p) => !named.includes(p));
      this.fitK();
    }
  }

  /** The picker starts from the set in place; who of it cannot be added again is asked at once. */
  startFromStatus(): void {
    this.chosen = this.status.people.map((p) => p.pubkey);
    this.k = this.status.configured ? this.status.k : DEFAULT_K;
    void this.askUpdate(this.chosen);
  }

  private async run<T>(work: () => Promise<T>): Promise<T | null> {
    this.busy = true;
    this.error = null;
    try {
      return await work();
    } catch (e) {
      this.error = asCloudError(e);
      return null;
    } finally {
      this.busy = false;
    }
  }

  /** The chosen people with the threshold: the shares go. */
  async save(): Promise<boolean> {
    const people = this.chosen
      .map((pubkey) => this.approved.find((c) => c.pubkey === pubkey))
      .filter((c): c is CloudContact => c !== undefined);
    const status = await this.run(() => socialApi.setup(this.k, people));
    if (status) this.status = status;
    else if (this.error?.code === 'trustee_needs_update') {
      // Refused for someone without a key record: who, is asked again; once named, the sentence with the names says it.
      await this.askUpdate(people.map((c) => c.pubkey));
      if (this.needUpdate.length > 0) this.error = null;
    }
    return status !== null;
  }

  /** «Заменить» one person: the picker without them. */
  replace(pubkey: string): void {
    this.startFromStatus();
    this.chosen = this.chosen.filter((p) => p !== pubkey);
  }

  async disable(): Promise<boolean> {
    const revoked = await this.run(() => socialApi.disable());
    if (revoked !== null) await this.load();
    return revoked !== null;
  }

  async check(): Promise<void> {
    const status = await this.run(() => socialApi.check());
    if (status) this.status = status;
  }

  /** Follows the state while the page is open; returns the way to stop. */
  async listen(): Promise<() => void> {
    if (!isTauri) return () => {};
    const { listen } = await import('@tauri-apps/api/event');
    this.unlisten.push(await listen<CloudTrustees>(TRUSTEES_EVENT, (e) => {
      this.status = e.payload;
      if (!e.payload.stale) forgetStaleTold();
    }));
    return () => {
      for (const stop of this.unlisten.splice(0)) stop();
    };
  }
}

/** The line of «Восстановление»: «Доверенные: k из n, доли живы» or none. */
export function trusteesLine(status: CloudTrustees | null, words: { of: (k: number, n: number) => string; alive: (alive: number, n: number) => string }): string {
  if (!status?.configured) return '';
  const line = words.of(status.k, status.n);
  return status.alive > 0 && !status.stale ? `${line} · ${words.alive(status.alive, status.n)}` : line;
}

/**
 * «The shares are sent» only when no share is owed (round 8 of the review,
 * 11), and never of a stale set (round 9, 2a).
 */
export function sharesSent(status: CloudTrustees): boolean {
  return status.configured && !status.stale && status.people.every((p) => !p.owed);
}

/**
 * Whether the screen says how the shares of the set went («доставлено n/n»,
 * «живы»): not for a stale set — another device of the owner dealt above
 * it, or its config is gone, and nothing of it is sent from here (round 9
 * of the review, 2a).
 */
export function showsDelivery(status: CloudTrustees): boolean {
  return !status.stale;
}

/** The mark of a trusted person on the screen; none for a stale set (round 9 of the review, 2a). */
export function trusteeMark(status: CloudTrustees, p: CloudTrustee): { tone: 'bad' | 'ok' | 'neutral'; key: ReturnType<typeof healthKey> } | null {
  if (!showsDelivery(status)) return null;
  const bad = p.health === 'not_delivered' || p.health === 'unconfirmed';
  return { tone: bad ? 'bad' : p.health === 'alive' ? 'ok' : 'neutral', key: healthKey(p.health) };
}

/** The sentence of why a set of trusted people is stale; a set with no reason told (an older backend) reads as replaced. */
export function staleKey(reason: CloudStaleReason | null | undefined): TranslationKey {
  switch (reason) {
    case 'turned_off':
      return 'cloud_trustees_stale_turned_off';
    case 'turned_off_here':
      return 'cloud_trustees_stale_turned_off_here';
    default:
      return 'cloud_trustees_stale_superseded';
  }
}

/**
 * What the screen of the trusted people says of a stale set: the sentence of its reason, and the way on — «turn off» again when
 * turning off here did not finish, otherwise setting the people up again (or nothing, if it is fine). `null` for a set that is not stale.
 */
export function staleNotice(status: CloudTrustees): { key: TranslationKey; hint: boolean; action: 'disable' | 'setup' } | null {
  if (!status.configured || !status.stale) return null;
  const here = status.stale_reason === 'turned_off_here';
  return { key: staleKey(status.stale_reason), hint: !here, action: here ? 'disable' : 'setup' };
}

/** The reason last told in a toast: the same reissue answers twice (the words, then their confirmation), and says it once. */
let told: CloudStaleReason | null = null;

/** The set stands again (or never went stale): the next stale answer is told anew. */
export function forgetStaleTold(): void {
  told = null;
}

/** A reissue or a confirmation went stale on the trusted people: said once, quietly, with the sentence of the reason. */
export function noteStale(reason: CloudStaleReason | null | undefined, tr: (key: TranslationKey) => string): void {
  if (!reason || reason === told) return;
  told = reason;
  toast.info(tr(staleKey(reason)));
}

export function trusteeOf(status: CloudTrustees, pubkey: string): CloudTrustee | undefined {
  return status.people.find((p) => p.pubkey === pubkey);
}

// ── «Помочь другу восстановить доступ» ───────────────────────────────────

export type HelpPhase = 'input' | 'looking' | 'shown' | 'sending' | 'sent' | 'closed';

export class HelpStore {
  phase = $state<HelpPhase>('input');
  view = $state<CloudHelpView | null>(null);
  error = $state<CloudError | null>(null);
  /** The mandatory checkbox: «говорил(а) голосом или лично». */
  spoke = $state(false);

  async lookup(input: string): Promise<void> {
    this.error = null;
    if (!input.trim()) {
      this.error = { code: 'bad_npub', message: 'empty', request_id: null };
      return;
    }
    this.phase = 'looking';
    this.spoke = false;
    try {
      this.view = await socialApi.helpLookup(input);
      this.phase = 'shown';
    } catch (e) {
      this.error = asCloudError(e);
      this.view = null;
      this.phase = 'input';
    }
  }

  /** «Подтвердить»: only with the checkbox, only for an open request whose code is not contradicted. */
  async confirmRequest(): Promise<void> {
    if (!this.view?.can_confirm || !this.spoke) {
      this.error = { code: 'confirm_required', message: 'the checkbox', request_id: null };
      return;
    }
    this.error = null;
    this.phase = 'sending';
    try {
      await socialApi.helpConfirm(true);
      this.phase = 'sent';
    } catch (e) {
      this.error = asCloudError(e);
      this.phase = 'shown';
    }
  }

  /** «Это не он — закрыть». */
  async close(): Promise<void> {
    try {
      await socialApi.helpClose();
    } catch {
      // Nothing was kept.
    }
    this.view = null;
    this.spoke = false;
    this.error = null;
    this.phase = 'closed';
  }

  reset(): void {
    this.view = null;
    this.spoke = false;
    this.error = null;
    this.phase = 'input';
  }
}

// ── «Через доверенных людей» ─────────────────────────────────────────────

/** At most so many looks one after the other (each a call of at most eight keys). */
const LOOKS_AT_ONCE = 8;

export class RecoverStore {
  view = $state<CloudRequestView>(IDLE_REQUEST);
  error = $state<CloudError | null>(null);
  busy = $state(false);
  recovered = $state<CloudRecovered | null>(null);

  /**
   * The key of the account: the proof, the request, the code. `forLock`:
   * from the locked screen of this device, which checks the key against its
   * account first (`not_this_account`).
   */
  async start(npub: string, forLock = false): Promise<void> {
    this.error = null;
    this.recovered = null;
    if (!npub.trim()) {
      this.error = { code: 'bad_npub', message: 'empty', request_id: null };
      return;
    }
    this.busy = true;
    this.view = { ...IDLE_REQUEST, phase: 'preparing', npub, for_lock: forLock };
    try {
      this.view = await socialApi.recoverStart(npub, forLock);
    } catch (e) {
      this.error = asCloudError(e);
      this.view = { ...IDLE_REQUEST, phase: 'failed', npub, error: this.error, for_lock: forLock };
    } finally {
      this.busy = false;
    }
  }

  /**
   * The request of this device as it stands, to open the screen on it: a
   * request for the lock when `forLock`, otherwise any; another one shows
   * as none (a start forgets it).
   */
  async load(forLock: boolean): Promise<void> {
    try {
      const view = await socialApi.recoverPoll();
      this.view = !forLock || view.for_lock ? view : IDLE_REQUEST;
    } catch (e) {
      this.error = asCloudError(e);
    }
  }

  /**
   * The key is together on a request for the lock: the lock of this device
   * opens under the new secret and the words come back once; null on a
   * refusal, which leaves the key together for another try.
   */
  async unlock(secret: CloudLockSecret): Promise<CloudUnlocked | null> {
    this.error = null;
    this.busy = true;
    try {
      const unlocked = await socialApi.recoverUnlock(secret);
      this.view = IDLE_REQUEST;
      return unlocked;
    } catch (e) {
      this.error = asCloudError(e);
      // The request may have run out meanwhile: the screen follows it.
      await this.load(true);
      return null;
    } finally {
      this.busy = false;
    }
  }

  /**
   * One look at the request while it prepares, waits, or holds a key: a key
   * found not to be the account's sends it back to waiting.
   */
  async poll(): Promise<void> {
    if (!['waiting', 'preparing', 'collected'].includes(this.view.phase)) return;
    try {
      this.view = await socialApi.recoverPoll();
    } catch (e) {
      this.error = asCloudError(e);
    }
  }

  /**
   * The key is together: whether the account has a lock, before anything is
   * written; `null` when the copy was not read. The request is looked at
   * after it either way: the look may have dropped keys that were not the
   * account's.
   */
  async peek(): Promise<boolean | null> {
    // The error of the last look is not this one's.
    this.error = null;
    try {
      return (await socialApi.recoverPeek()).lock;
    } catch (e) {
      const error = asCloudError(e);
      // No look was made (the keys together are not the owner's set, or
      // enough were looked at): the secret is asked, nothing went wrong.
      if (error.code !== 'not_collected') this.error = error;
      return null;
    } finally {
      await this.follow();
    }
  }

  /**
   * The key is together: the copy is read, and read again while a look that
   * found nothing dropped keys and another key is together (`tried` moved);
   * a look that drops nothing is not repeated. With the `tried` the answer
   * belongs to: the screen looks again when it moves later.
   */
  async look(): Promise<{ lock: boolean | null; tried: number }> {
    for (let i = 0; i < LOOKS_AT_ONCE; i++) {
      const before = this.view.tried;
      const lock = await this.peek();
      if (lock !== null || this.view.phase !== 'collected' || this.view.tried === before) {
        return { lock, tried: this.view.tried };
      }
    }
    return { lock: null, tried: this.view.tried };
  }

  /**
   * The key is together: the restore with the new secret of the lock;
   * `withoutVault` after `vault_unreachable`, the identity and the lock alone.
   */
  async finish(secret: CloudRestoreSecret, withoutVault = false): Promise<boolean> {
    this.error = null;
    this.busy = true;
    try {
      this.recovered = await socialApi.recoverFinish(secret, withoutVault);
      this.view = { ...this.view, phase: 'restored' };
      return true;
    } catch (e) {
      this.error = asCloudError(e);
      // A key found not to be the account's went: the screen follows.
      await this.follow();
      return false;
    } finally {
      this.busy = false;
    }
  }

  /** The request as it stands now, the error of the step kept. */
  private async follow(): Promise<void> {
    try {
      this.view = await socialApi.recoverPoll();
    } catch {
      // The next poll tries again.
    }
  }

  async cancel(): Promise<void> {
    try {
      await socialApi.recoverCancel();
    } catch {
      // The request expires on the server by itself.
    }
    this.view = IDLE_REQUEST;
    this.error = null;
  }
}

/** The phases of a request for the lock that the locked screen opens on again. */
const LOCK_RUNNING: CloudRequestPhase[] = ['preparing', 'waiting', 'collected'];

/** Whether `view` is a request for the lock of this device that still runs. */
export function runsForLock(view: CloudRequestView): boolean {
  return view.for_lock && LOCK_RUNNING.includes(view.phase);
}

/** `LockRecoverWay.running`: a request for the lock runs on this device. */
export async function lockRequestRunning(): Promise<boolean> {
  return runsForLock(await socialApi.recoverPoll());
}

/** `LockRecoverWay.forget`: the lock opened another way, a request for it is let go. */
export async function forgetLockRequest(): Promise<void> {
  const view = await socialApi.recoverPoll();
  if (view.for_lock && view.phase !== 'idle') await socialApi.recoverCancel();
}

// ── The alerts of the owner's live device ────────────────────────────────

/** The refusals of a cancel that say the request is over anyway (cloud-api.md 5.4). */
const OVER_CODES = ['request_closed', 'not_found'];

/** A banner of the cloud: the newest of the alerts it stands for, and every one it closes. */
export interface FoldedAlert {
  alert: CloudAlert;
  ids: string[];
}

/**
 * One banner per notice: alerts of the same kind that are not of a request of their own (each request keeps its
 * «Это не я — отменить») say the same words, and they fold into the newest of them; closing it closes them all.
 * Three reads of the escrow stood as three identical cards over the page (QA 2026-12-10, D9).
 */
export function foldAlerts(alerts: CloudAlert[]): FoldedAlert[] {
  const out: FoldedAlert[] = [];
  for (const alert of alerts) {
    const same = alert.request_id ? undefined : out.find((o) => !o.alert.request_id && o.alert.t === alert.t);
    if (!same) {
      out.push({ alert, ids: [alert.id] });
      continue;
    }
    same.ids.push(alert.id);
    if (alert.at > same.alert.at) same.alert = alert;
  }
  return out;
}

export class AlertsStore {
  alerts = $state<CloudAlert[]>([]);
  busy = $state(false);
  error = $state<CloudError | null>(null);
  /** The answer of the last cancel, with the freeze. */
  cancelled = $state<CloudCancelled | null>(null);
  /**
   * The requests this device knows to be over, by `request_id`: cancelled
   * here (the answer, with the freeze), cancelled on another device (its
   * alert was taken down, `cancelled` without a date), or refused by the
   * server as over (`closed`). The card of such a request in the chat with
   * the bot offers no «Это не я — отменить». Kept for the run of the app.
   */
  closed = $state<Record<string, CloudCancelled>>({});
  /** Alerts closed by hand here: their going says nothing of the request. */
  private dismissed = new Set<string>();
  private unlisten: (() => void)[] = [];

  /**
   * The alerts a banner tells of. A read of the escrow this device made itself — a restore by the 12 words here — is
   * no warning on this device (QA 2026-12-10, F6): its card in the chat says what happened in calm words, and the
   * other devices of the account are warned as ever.
   */
  get warnings(): CloudAlert[] {
    return this.alerts.filter((a) => !a.own);
  }

  /** Whether the card `id` tells of a read of the escrow this device made itself. */
  ownRead(id: string): boolean {
    return this.alerts.some((a) => a.id === id && a.own === true);
  }

  /** The alerts as the module has them now; one of a request that went without being closed here was cancelled elsewhere. */
  take(next: CloudAlert[]): void {
    for (const a of this.alerts) {
      const id = a.request_id;
      if (!id || this.dismissed.has(a.id) || id in this.closed || next.some((n) => n.request_id === id)) continue;
      this.closed = { ...this.closed, [id]: { state: 'cancelled', frozen_until: null } };
    }
    this.alerts = next;
  }

  async load(): Promise<void> {
    try {
      this.alerts = await socialApi.alerts();
    } catch {
      this.alerts = [];
    }
  }

  /** «Это не я — отменить». */
  async cancel(requestId: string): Promise<boolean> {
    this.busy = true;
    this.error = null;
    try {
      this.cancelled = await socialApi.cancelRequest(requestId);
      this.closed = { ...this.closed, [requestId]: this.cancelled };
      this.alerts = this.alerts.filter((a) => a.request_id !== requestId);
      return true;
    } catch (e) {
      this.error = asCloudError(e);
      // Over on the server: nothing is left to cancel, here or from the card in the chat.
      if (OVER_CODES.includes(this.error.code)) this.closed = { ...this.closed, [requestId]: { state: 'closed', frozen_until: null } };
      return false;
    } finally {
      this.busy = false;
    }
  }

  /** Closes every alert a folded banner stands for. */
  async dismissAll(ids: string[]): Promise<void> {
    await Promise.all(ids.map((id) => this.dismiss(id)));
  }

  async dismiss(id: string): Promise<void> {
    this.dismissed.add(id);
    this.alerts = this.alerts.filter((a) => a.id !== id);
    try {
      await socialApi.dismissAlert(id);
    } catch {
      // Gone from the screen anyway.
    }
  }

  async listen(): Promise<() => void> {
    if (!isTauri) return () => {};
    const { listen } = await import('@tauri-apps/api/event');
    this.unlisten.push(await listen<CloudAlert[]>(ALERTS_EVENT, (e) => this.take(e.payload)));
    return () => {
      for (const stop of this.unlisten.splice(0)) stop();
    };
  }
}

export const alertsStore = new AlertsStore();
