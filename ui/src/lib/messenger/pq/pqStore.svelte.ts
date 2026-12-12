// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The post-quantum protection as the screens see it (internal/pq-plan.md, task 2е): the state of
// this device (`messenger_pq_status`), the marks of the chats and of the groups, and the events
// `pq.state`, `pq.pending`, `pq.opened`, `pq.peer_word`, `pq.peer_seal`, `pq.peer_key`, `pq.key_changed`, `pq.verified`, `pq.copies`, `group.pq`. Nothing is
// sent by itself on a word of the relays: `peerWords` only tells a screen that its refused send
// may be tried again.

import { get } from 'svelte/store';
import { t } from '$lib/core/i18n';
import { toast } from '$lib/core/ui/toast.svelte';
import { messengerApi, type MessengerUiEvent, type PqBackupMade, type PqKeyChange, type PqMark, type PqStatus, type PqPeerView } from '../api';
import { applyCopies, doneKey, isStatus, parseDone, requiredScreen, sameChange, type PqDone } from './logic';

type Payload = Record<string, unknown>;

class PqStore {
  status = $state<PqStatus | null>(null);
  /** Whether the account has Veydan Cloud: its twelve words are the copy then, the backup line otherwise. */
  cloud = $state(false);
  /** The account the screen of D30 is dealt with for. */
  private account = '';
  private doneFlag = $state<PqDone | null>(null);
  /** The first read of the status failed (or was no status): the next `pq.state` reads it whole again. */
  private statusFailed = false;
  /** Marks of the chats by the hex key of the peer; of the groups by id. */
  chatMarks = $state<Record<string, PqMark>>({});
  groupMarks = $state<Record<string, PqMark>>({});
  /** `applies` of a group, as `group.pq` told it (a private group I am in). */
  groupApplies = $state<Record<string, boolean>>({});
  /** The words of the relays that came: per peer, how many times (a screen watches the number). */
  peerWords = $state<Record<string, number>>({});
  /** Keys of the marks asked and in flight or done; a failed ask is told here and tried once more on the next open. */
  private asked = new Set<string>();
  private failures = new Map<string, number>();

  /** «Not now» on the screen of a device to be confirmed: the strip above the chats stays, until the app starts again. */
  private postponed = $state(false);

  /**
   * «Later» on the screen of a wait: what it waited for then (`enabling`). The screen stays down while the status says
   * the same; another word (or none, or the protection on) brings it back by itself.
   */
  postponedWait = $state<string | null>(null);

  /** The changes of the key of a person, oldest first, by their hex key: read when their chat opens, added by `pq.key_changed`. */
  keyChanges = $state<Record<string, PqKeyChange[]>>({});

  private addChange(peer: string, c: PqKeyChange) {
    const have = this.keyChanges[peer] ?? [];
    if (have.some((x) => sameChange(x, c))) return;
    this.keyChanges = { ...this.keyChanges, [peer]: [...have, c].sort((a, b) => a.at - b.at) };
  }

  /** Reads the changes of the key of a person (a chat with them opened). A failed read shows nothing and breaks nothing. */
  async loadKeyChanges(peer: string) {
    try {
      const list = await messengerApi.pq.keyChanges(peer);
      if (!Array.isArray(list)) return;
      for (const c of list) {
        if (c && Number.isFinite(c.at)) this.addChange(peer, { from_gen: Number(c.from_gen) || 0, to_gen: Number(c.to_gen) || 0, at: Number(c.at) });
      }
    } catch { /* no lines: the chat reads as before */ }
  }

  screen = $derived.by(() => {
    const enabling = this.status?.enabling;
    const waiting = enabling && enabling !== this.postponedWait ? enabling : null;
    const screen = requiredScreen(this.status, this.doneFlag, { origin: this.status?.origin, enabling: waiting });
    return screen === 'confirm' && this.postponed ? null : screen;
  });

  /** Put the waiting off: the strip above the chats says that the protection comes by itself. */
  postponeWait() {
    this.postponedWait = this.status?.enabling ?? null;
  }

  /** Takes a status in; a wait that is over (or never was) forgets that it was put off. */
  private take(status: PqStatus | null) {
    this.status = status;
    if (!status?.enabling) this.postponedWait = null;
  }

  /** Put the confirming off: this device reads nothing new that is protected, and the strip says so. */
  postpone() {
    this.postponed = true;
  }

  /** The strip asks for the screen again. */
  reconfirm() {
    this.postponed = false;
  }

  /** Reads the status and, for the screen of D30, whether the account has Cloud. */
  async load(account?: string) {
    if (account !== undefined && account !== this.account) {
      this.account = account;
      this.doneFlag = readFlag(account);
    }
    const [status] = await Promise.all([messengerApi.pq.status().catch(() => null), this.readCloud()]);
    this.statusFailed = !isStatus(status);
    this.take(isStatus(status) ? status : null);
    if (this.statusFailed) this.retryStatusOnce();
  }

  /** Counts the reads of Cloud: an answer older than the last read asked is not taken. */
  private cloudReads = 0;

  /**
   * Whether the account has Veydan Cloud, read again (R1 of the second QA of 2026-12-10): read once at the start, it
   * said no behind the lock and before Cloud was turned on, and the row of the 12 words and the words of the screen of
   * D30 stayed away until a restart. Read after an unlock and when the session comes up (store.svelte.ts), when Cloud
   * is turned on or off or an account is restored by its words (`cloudEventChanges`), and where a screen that shows
   * the words opens. The newest read wins.
   */
  async readCloud(): Promise<void> {
    const read = ++this.cloudReads;
    const has = await messengerApi.pq.hasCloud().catch(() => false);
    if (read === this.cloudReads) this.cloud = has;
  }

  /**
   * A status that failed at the start is read once more, on the next focus of the window or after a minute,
   * whichever comes first (no loop: a second failure waits for `pq.state`, which reads it whole again).
   */
  private retried = false;
  private retryStatusOnce() {
    if (this.retried) return;
    this.retried = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const go = () => {
      if (timer !== undefined) clearTimeout(timer);
      if (typeof removeEventListener === 'function') removeEventListener('focus', go);
      if (this.statusFailed) this.load().catch(() => {});
    };
    timer = setTimeout(go, 60_000);
    if (typeof addEventListener === 'function') addEventListener('focus', go, { once: true });
  }

  /** Only the status, again (a copy was made, a device was confirmed). */
  async reload() {
    const status = await messengerApi.pq.status();
    this.statusFailed = !isStatus(status);
    this.take(isStatus(status) ? status : this.status);
  }

  /**
   * A key backup was made and the screen it stood on was left before the person said it is kept (№1 of the review of
   * 2026-12-12): it is no copy, and it cannot be shown again. A screen that makes one says so and offers a new one. For
   * this run of the app: gone once a backup is said to be kept, and with the account.
   */
  lineUnkept = $state(false);

  /** A key backup made (`messenger_identity_export`): the line and what names it. Nothing counts yet. */
  makeLine(password: string): Promise<PqBackupMade> {
    return messengerApi.identity.export(password);
  }

  /**
   * The person says a key backup is kept: the messenger is told by the names its making gave it (never by what the status
   * says now), notes it and tells `pq.copies`; the status is read again. A refusal (`pq_backup_stale`: the key changed
   * since it was made) is thrown, and nothing counts.
   */
  async keepLine(made: Pick<PqBackupMade, 'generation' | 'mark'>): Promise<void> {
    await messengerApi.pq.backupKept(made.generation, made.mark);
    this.lineUnkept = false;
    await this.reload().catch(() => {});
  }

  /** The person dealt with the screen of D30: it does not come back. */
  finish() {
    this.doneFlag = { generation: this.status?.generation ?? 0 };
    writeFlag(this.account, this.doneFlag);
  }

  /**
   * The screen is dealt with for `generation` of `account` without being shown: a new account whose backup, kept at the
   * first start, carries its protection key (F1 of the QA of 2026-12-10, pq-plan D38) — the copy the screen asks for is
   * made, and there is no other device to confirm.
   */
  doneAt(account: string, generation: number) {
    const done = { generation };
    writeFlag(account, done);
    if (account === this.account) this.doneFlag = done;
  }

  /** The mark of the chat with a peer; asked once, told again by the events that change it, tried again once after a failure. */
  chatMark(peer: string | null | undefined): PqMark | null {
    if (!peer) return null;
    if (this.shouldAsk(peer)) void this.loadChatMark(peer);
    return this.chatMarks[peer] ?? null;
  }

  /** What the block «Шифрование», the header and the warning of a chat read of a person (`messenger_pq_peer`, plan 7а):
   *  asked once, read again on every event that can change it, by their hex key. */
  peerViews = $state<Record<string, PqPeerView>>({});

  peerView(peer: string | null | undefined): PqPeerView | null {
    if (!peer) return null;
    if (this.shouldAsk(`p:${peer}`)) void this.loadPeerView(peer);
    return this.peerViews[peer] ?? null;
  }

  async loadPeerView(peer: string) {
    const key = `p:${peer}`;
    const epoch = this.epoch;
    const read = (this.peerReads[peer] ?? 0) + 1;
    this.peerReads[peer] = read;
    this.asked.add(key);
    try {
      const view = await messengerApi.pq.peer(peer);
      // Taken into the map of now (several reads run at once on `pq.state`), and only the newest read of this person,
      // of this account: an answer that comes after a newer one, or after a reset, is dropped.
      if (epoch !== this.epoch || this.peerReads[peer] !== read) return;
      this.peerViews = { ...this.peerViews, [peer]: view };
      this.failures.delete(key);
    } catch {
      if (epoch === this.epoch) this.failed(key);
    }
  }
  /** The reads of each person, to keep the newest answer; `epoch` moves on a reset (another account). */
  private peerReads: Record<string, number> = {};
  private markReads: Record<string, number> = {};
  private epoch = 0;

  private reloadPeerView(peer: string) {
    if (peer in this.peerViews) void this.loadPeerView(peer);
  }

  async loadChatMark(peer: string) {
    const epoch = this.epoch;
    const read = (this.markReads[peer] ?? 0) + 1;
    this.markReads[peer] = read;
    this.asked.add(peer);
    try {
      const mark = await messengerApi.pq.chatMark(peer);
      // Only the newest read of this person, of this account: an answer asked before an event that changed it, which
      // comes after the answer asked on that event, is dropped.
      if (epoch !== this.epoch || this.markReads[peer] !== read) return;
      this.chatMarks = { ...this.chatMarks, [peer]: mark };
      this.failures.delete(peer);
    } catch {
      this.failed(peer); /* no mark: none is drawn */
    }
  }

  groupMark(id: string): PqMark | null {
    if (this.shouldAsk(`g:${id}`)) void this.loadGroupMark(id);
    return this.groupMarks[id] ?? null;
  }

  async loadGroupMark(id: string) {
    const key = `g:${id}`;
    this.asked.add(key);
    try {
      const mark = await messengerApi.pq.groupMark(id);
      this.groupMarks = { ...this.groupMarks, [id]: mark };
      this.failures.delete(key);
    } catch {
      this.failed(key);
    }
  }

  /** Never asked, or asked and failed once: the next open asks again (and then no more until an event says so). */
  private shouldAsk(key: string): boolean {
    if (!this.asked.has(key)) return true;
    return this.failures.get(key) === 1 && !this.retrying.has(key) ? (this.retrying.add(key), true) : false;
  }
  private retrying = new Set<string>();
  private failed(key: string) {
    this.failures.set(key, (this.failures.get(key) ?? 0) + 1);
  }

  /** What changed under every mark: the ones known are read again, the others are read when they are first asked. */
  private refreshMarks() {
    this.failures.clear();
    this.retrying.clear();
    for (const peer of Object.keys(this.chatMarks)) void this.loadChatMark(peer);
    for (const id of Object.keys(this.groupMarks)) void this.loadGroupMark(id);
    for (const peer of Object.keys(this.peerViews)) void this.loadPeerView(peer);
    // A mark that failed to load is asked afresh at its next open.
    for (const key of [...this.asked]) {
      const known = key.startsWith('g:') ? key.slice(2) in this.groupMarks : key.startsWith('p:') ? key.slice(2) in this.peerViews : key in this.chatMarks;
      if (!known) this.asked.delete(key);
    }
  }

  handleEvent(ev: MessengerUiEvent) {
    const p = (ev.payload ?? {}) as Payload;
    switch (ev.name) {
      case 'pq.state':
        // A copy of the account brought the key that stands in place of the one here: told once, quietly; nothing is to be done.
        if (p.switched === true) toast.info(get(t)('msg_pq_switched'));
        // While `off` (and, once the key is made, `unpublished`) the event carries what the turning on, or the telling of the key,
        // waits for: shown at once, then the status is read whole.
        if (this.status && (p.state === 'off' || p.state === 'unpublished') && 'enabling' in p) {
          this.take({
            ...this.status,
            state: p.state,
            enabling: typeof p.enabling === 'string' ? p.enabling : null,
            enabling_relays: Array.isArray(p.enabling_relays) ? p.enabling_relays.map(String) : undefined,
          });
        }
        // The shape is the status without the copies: read it whole (and again from the start, if the first read failed).
        if (this.statusFailed) this.load().catch(() => {});
        else this.reload().catch(() => {});
        // The marks follow the state: what was asked before may read otherwise now.
        this.refreshMarks();
        break;
      case 'pq.copies': {
        // A copy was said to be kept, taken, written or forgotten: the marks are put in without a full reading.
        const dropped = p.escrow_generation === null && this.status?.escrow_generation != null;
        if (this.status) this.take(applyCopies(this.status, p));
        // The note of the escrow went (the words of this device were replaced on another one, or the copies were
        // forgotten): what decides the words now is what the cards of the other devices say (`escrow_elsewhere`), which the
        // event does not carry and which may have come after the status was read — the look that learnt of the
        // replacement is woken by such a card. The status is read whole (№3 of the review of 2026-12-12, the review of
        // the seams).
        if (dropped) this.reload().catch(() => {});
        break;
      }
      case 'pq.pending':
        if (this.status) this.status = { ...this.status, pending: Number(p.count) || 0 };
        break;
      case 'pq.opened': {
        const n = Number(p.count) || 0;
        if (n > 0) toast.info(get(t)('msg_pq_opened', { n: String(n) }));
        this.reload().catch(() => {});
        break;
      }
      case 'pq.peer_word':
        if (typeof p.peer === 'string') {
          this.peerWords = { ...this.peerWords, [p.peer]: (this.peerWords[p.peer] ?? 0) + 1 };
          this.failures.delete(p.peer);
          void this.loadChatMark(p.peer);
          this.reloadPeerView(p.peer);
        }
        break;
      case 'pq.key_changed':
        // The key of the peer was replaced by a greater generation: what the mark of its chat says may have changed.
        // `from_gen == to_gen` is another key under the same generation: the line says it all the same.
        if (typeof p.pubkey === 'string') {
          this.addChange(p.pubkey, { from_gen: Number(p.from_gen) || 0, to_gen: Number(p.to_gen) || 0, at: Number(p.at) || Math.floor(Date.now() / 1000) });
          if (p.pubkey in this.chatMarks) void this.loadChatMark(p.pubkey);
          // The code is of the keys: a check made before the change is no longer the code of now.
          this.reloadPeerView(p.pubkey);
        }
        break;
      case 'pq.peer_key':
        // The first key of the person came, or the first word that they have none (№5 of the review of 2026-12-12): the
        // mark of their chat and their block read again, asked or in flight. No line in the chat: no key changed.
        if (typeof p.peer === 'string') {
          this.failures.delete(p.peer);
          if (this.asked.has(p.peer)) void this.loadChatMark(p.peer);
          if (this.asked.has(`p:${p.peer}`)) void this.loadPeerView(p.peer);
        }
        break;
      case 'pq.peer_seal':
        if (typeof p.peer === 'string') {
          this.loadChatMark(p.peer);
          this.reloadPeerView(p.peer);
        }
        break;
      case 'pq.verified':
        // Checked or taken back here, a snapshot of another device of mine brought it, or their key was replaced quietly:
        // what is on screen is read again; a person never asked is read when first shown.
        if (typeof p.peer === 'string') this.reloadPeerView(p.peer);
        break;
      case 'group.pq': {
        const id = String(p.group_id ?? '');
        if (!id) break;
        this.groupApplies = { ...this.groupApplies, [id]: p.applies === true };
        this.loadGroupMark(id);
        break;
      }
    }
  }

  reset() {
    this.status = null;
    this.cloud = false;
    this.cloudReads++;
    this.account = '';
    this.doneFlag = null;
    this.statusFailed = false;
    this.retried = false;
    this.postponed = false;
    this.postponedWait = null;
    this.lineUnkept = false;
    this.keyChanges = {};
    this.chatMarks = {};
    this.peerViews = {};
    this.peerReads = {};
    this.markReads = {};
    this.epoch++;
    this.groupMarks = {};
    this.groupApplies = {};
    this.peerWords = {};
    this.asked.clear();
    this.failures.clear();
    this.retrying.clear();
  }
}

/**
 * The events of the module Cloud after which the account may have Cloud, or no longer (R1 of the second QA of
 * 2026-12-10): an activation of the free plan, a restore by the 12 words, the account deleted. Named here as the
 * messenger names the other commands and events of Cloud it reads (onboarding/cloud.svelte.ts): no import of the module.
 */
export const CLOUD_EVENTS = ['cloud://activation', 'cloud://restore', 'cloud://account-deleted'] as const;

/** Whether an event of `CLOUD_EVENTS` is the end that changes whether the account has Cloud: an activation or a restore done, a deletion. */
export function cloudEventChanges(name: string, payload: unknown): boolean {
  const phase = (payload as { phase?: unknown } | null)?.phase;
  if (name === 'cloud://account-deleted') return true;
  return (name === 'cloud://activation' || name === 'cloud://restore') && phase === 'done';
}

function readFlag(account: string): PqDone | null {
  try {
    return account ? parseDone(localStorage.getItem(doneKey(account))) : null;
  } catch {
    return null;
  }
}

function writeFlag(account: string, done: PqDone) {
  try {
    if (account) localStorage.setItem(doneKey(account), JSON.stringify(done));
  } catch { /* no storage: the screen is dealt with for this page only */ }
}

export const pqStore = new PqStore();
