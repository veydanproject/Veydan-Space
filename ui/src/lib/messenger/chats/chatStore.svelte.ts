// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// Chat list and the open conversation. Fed by runtime events that the
// module store forwards here; knows nothing about identity or relays.

import {
  messengerApi,
  type BotCard,
  type DmAction,
  type MessengerBatch,
  type MessengerChat,
  type MessengerMessage,
  type MessengerPoster,
  type MessengerRecording,
  type MessengerUiEvent,
  type TextFormat,
} from '../api';
import { usageStore } from '../shared/emoji/usageStore.svelte';
import { coalesce, type Coalesced } from '../shared/coalesce';
import { keepUnchanged, same } from '../shared/keep';
import { chatAddress } from './address';
import type { PhotoQuality } from '../media/photoQuality';
import { chatKind } from './sections';
import { tileUrls } from '../media/tileUrls';
import { SENDING_PREFIX, forgetViewKeys, isSending, keepViewKey, quoteOf, sendingSig, sigOf, viewKey } from './sending';

const PAGE = 50;
/** Bursts of events fold into one read of the list, of the open window. */
const CHATS_DELAY_MS = 200;
const WINDOW_DELAY_MS = 150;
/** What comes in the open chat is marked read at most once a second, the last of it always. */
const MARK_GAP_MS = 1000;

/** The order of a window: by time, then by id. */
function byTime(a: MessengerMessage, b: MessengerMessage): number {
  return a.created_at - b.created_at || a.id.localeCompare(b.id);
}

/**
 * `list` with `m` put where a sort by `byTime` puts it (a sort is stable: `m`
 * goes after what compares equal to it). A list already in that order takes
 * it by one search, at its end most often; any other is sorted as a whole,
 * as before, so the result is always the sort's.
 */
export function insertByTime(list: MessengerMessage[], m: MessengerMessage): MessengerMessage[] {
  const n = list.length;
  if (n === 0 || byTime(list[n - 1], m) <= 0) {
    if (inOrder(list)) return [...list, m];
  } else if (inOrder(list)) {
    let lo = 0;
    let hi = n;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (byTime(list[mid], m) <= 0) lo = mid + 1;
      else hi = mid;
    }
    return [...list.slice(0, lo), m, ...list.slice(lo)];
  }
  return [...list, m].sort(byTime);
}

function inOrder(list: MessengerMessage[]): boolean {
  for (let i = 1; i < list.length; i++) if (byTime(list[i - 1], list[i]) > 0) return false;
  return true;
}
/** How many of the newest messages are read to find the card a chat ends with (system lines stand among them). */
const TAIL_PAGE = 8;
/** A stored text is the one sent here only when it was made no earlier than this before the send (the same words of long ago are another). */
const SENT_SLACK_SECS = 5;
/** How many stored messages of sends that settled are kept from being taken for another send (`_settled`). */
const SETTLED_KEPT = 64;

/**
 * A text of mine on its way (chats/sending.ts): `local` is what the page
 * shows under `key` until the runtime gave the stored message; `real` is
 * the stored message that took its place, when an event or a read brought
 * it before the command answered.
 */
interface Sending {
  key: string;
  local: MessengerMessage;
  sig: string;
  real: MessengerMessage | null;
}

/** The card of the bot a chat ends with, and when it was written. */
export interface TailCard {
  at: number;
  card: BotCard;
}

/**
 * The runtime adds a contact on its own (the first message to a stranger, a
 * request or an accept) and says nothing of it, so the new chat dialog would
 * not find that person. The module store imports this one: reached late.
 */
function refreshContacts() {
  import('../store.svelte').then((m) => m.messengerStore.refreshContacts()).catch(() => {});
}

/**
 * The peer's profile is asked again at every opening of a chat of two, from
 * the list, a notification or a link alike: a name changed since the start
 * comes in while the chat is shown. In the background; the reply is a
 * `profile.updated` the names follow.
 */
function askProfile(chatId: string) {
  if (!chatId.startsWith('dm:')) return;
  const peer = chatId.slice(3);
  Promise.resolve()
    .then(() => messengerApi.profiles.request(peer))
    .catch(() => {});
}

/**
 * Whether the lock of the app is closed, as its events (`lock://locked`,
 * `lock://unlocked`) tell; the module store follows them. The screen of
 * the lock leaves the document visible, so this is asked too.
 */
export const lockSight = $state({ locked: false });

/**
 * The chats are on the screen: the page is visible and not behind the lock.
 * What comes otherwise is not seen: not marked read, not counted as presence.
 */
export function inSight(): boolean {
  return document.visibilityState === 'visible' && !lockSight.locked;
}

class ChatStore {
  chats = $state<MessengerChat[]>([]);
  /**
   * The list was read since the start (or the lock, a logout): until then an empty
   * `chats` is not «no chats yet» — the list shows nothing rather than say so and
   * then fill (a start looked like the app drawing itself anew).
   */
  loaded = $state(false);
  activeId = $state<string | null>(null);
  messages = $state<MessengerMessage[]>([]);
  hasMore = $state(false);
  loading = $state(false);
  loadingOlder = $state(false);
  /** Bumped whenever a message lands at the bottom; the view scrolls on it. */
  tailTick = $state(0);
  /** A message to bring into view once its chat shows it (the list of transfers asks). */
  jumpTo = $state<{ chatId: string; messageId: string } | null>(null);
  /** A chat to show filtered by a search once it is open (a match of the search across the chats was pressed). */
  openSearch = $state<{ chatId: string; query: string } | null>(null);
  /** Bumped when the store is emptied (lock, logout): a page showing a chat loads it again. */
  resets = $state(0);
  /**
   * Chats whose newest message is a card of the bot of Veydan Cloud. A card
   * has no text, so the runtime gives the list no preview of it: the list
   * and a notice word it by its type from here.
   */
  tailCards = $state<Record<string, TailCard>>({});
  /** The newest message of a chat without a preview, as last looked at: asked once per message. */
  private _tailsSeen = new Map<string, number>();
  /** The list and the open window, each read by one run at a time (shared/coalesce). */
  private _chatsRefresh = coalesce(() => this.loadChats(), { delay: CHATS_DELAY_MS });
  private _windowReload = coalesce(() => this.reloadWindow(), { delay: WINDOW_DELAY_MS });
  /**
   * The reads of the list and of the window are numbered; an answer is taken
   * only when no read asked after it was taken already: a direct read and a
   * scheduled one may still run at once, and the older answer may come last.
   */
  private _chatsSeq = 0;
  private _chatsTaken = 0;
  private _windowSeq = 0;
  private _windowTaken = 0;
  /** What came in each chat while it was open and seen, to be marked read (`markSeen`), by chat. */
  private _marks = new Map<string, Coalesced>();
  /**
   * What events brought to the open chat while a page of it was read: the
   * page was read before they were stored, and laid over the window it
   * would drop them (a message that came as the chat a notification opens
   * was opening stayed away until the next start).
   */
  private _arrived = new Map<string, MessengerMessage>();
  private _reading = 0;
  /**
   * The texts of mine on their way, by chat, in the order they were sent:
   * shown at once, kept here so a read of the window (which does not know
   * them) and a chat left and opened again do not lose them.
   */
  private _sending = new Map<string, Sending[]>();
  private _sendSeq = 0;
  /**
   * The stored messages of the sends of this run that settled, the newest
   * last: each is the message of its own send and never fills the bubble of
   * another send of the same words (sent again within `SENT_SLACK_SECS`).
   * Only the newest are kept: an older one is out of that reach.
   */
  private _settled = new Set<string>();

  get active(): MessengerChat | null {
    return this.chats.find((c) => c.id === this.activeId) ?? null;
  }

  get totalUnread(): number {
    // Muted chats keep their own counter but stay out of the total, and so
    // do the requests of strangers: they wait in a folder of their own and
    // must not call the user back to the app.
    return this.unreadOf();
  }

  /** The same count, of the chats between two (`dm`) or of the groups only: the badges of the sections. */
  unreadOf(kind?: 'dm' | 'group'): number {
    return this.chats.reduce((n, c) => n + (c.archived || c.is_muted || c.mode === 'request_received' || (kind && chatKind(c) !== kind) ? 0 : c.unread), 0);
  }

  /**
   * The list read. The chats that did not change keep their objects, so
   * their rows are not drawn again. An answer older than one taken is
   * dropped: the list shown then is newer than this call.
   */
  async loadChats() {
    const seq = ++this._chatsSeq;
    const list = await messengerApi.chats.list(true);
    if (seq <= this._chatsTaken) return;
    this._chatsTaken = seq;
    const kept = keepUnchanged(this.chats, list);
    if (kept !== this.chats) this.chats = kept;
    this.loaded = true;
    this.readTails().catch(() => {});
  }

  /**
   * The card `chat` ends with, when its newest message is one. A chat whose
   * newest message has words of its own has its preview and no card here.
   */
  tailCard(chat: Pick<MessengerChat, 'id' | 'last_preview' | 'last_message_at'>): BotCard | null {
    if (chat.last_preview != null || chat.last_message_at == null) return null;
    const tail = this.tailCards[chat.id];
    return tail && tail.at === chat.last_message_at ? tail.card : null;
  }

  /**
   * Chats of two that end with a message without a preview: their newest
   * messages are read once to see whether that message is a card. Only the
   * chat with the bot (and a message of a kind this app does not know) is
   * ever asked.
   */
  private async readTails() {
    for (const c of this.chats) {
      const at = c.last_message_at;
      if (c.kind !== 'dm' || c.last_preview != null || at == null) continue;
      if (this.tailCards[c.id]?.at === at || this._tailsSeen.get(c.id) === at) continue;
      this._tailsSeen.set(c.id, at);
      let page: MessengerMessage[];
      try {
        page = await messengerApi.chats.messages(c.id, undefined, TAIL_PAGE);
      } catch {
        this._tailsSeen.delete(c.id);
        continue;
      }
      // A message came while the chat was read: this page is of a moment before it.
      if (this._tailsSeen.get(c.id) !== at) continue;
      // What was read is what the chat ends with: a card kept of a later
      // message, removed since, gives way to it.
      const newest = page.findLast((m) => m.content_type !== 'system' && !m.deleted);
      this.setTail(c.id, newest?.bot_card ? { at: newest.created_at, card: newest.bot_card } : null);
    }
  }

  /** A message as it comes: a card of the bot is kept as the end of its chat, anything later than a kept card drops it. */
  private noteTail(m: MessengerMessage) {
    if (m.content_type === 'system') return;
    // The chat moved: what was read of its end is of another moment, and
    // is read again if the list comes back to it (the message removed).
    this._tailsSeen.delete(m.chat_id);
    const kept = this.tailCards[m.chat_id];
    if (m.bot_card && !m.deleted) {
      if (!kept || m.created_at >= kept.at) this.setTail(m.chat_id, { at: m.created_at, card: m.bot_card });
    } else if (kept && m.created_at >= kept.at) {
      this.setTail(m.chat_id, null);
    }
  }

  private setTail(chatId: string, tail: TailCard | null) {
    const { [chatId]: _was, ...rest } = this.tailCards;
    this.tailCards = tail ? { ...rest, [chatId]: tail } : rest;
  }

  /**
   * Coalesce bursts (history sync delivers hundreds of events): one read of
   * the list at a time, and one more after it for whatever came meanwhile.
   */
  scheduleChatsRefresh() {
    this._chatsRefresh.schedule();
  }

  private scheduleWindowReload() {
    this._windowReload.schedule();
  }

  /**
   * A message came in the open chat while it is seen: the chat is marked
   * read at once, then at most once a second while more come, the last of
   * them always (one command per message was a write and two events of the
   * runtime each, hundreds after a reconnect). Each chat has its own: a
   * mark waiting for a chat goes to that chat, never to the next one.
   */
  private markSeen(chatId: string) {
    let mark = this._marks.get(chatId);
    if (!mark) {
      mark = coalesce(
        () => {
          // Behind the lock the command refuses it; what comes after the lock is not seen.
          if (lockSight.locked) return;
          return messengerApi.chats.markRead(chatId);
        },
        { delay: 0, gap: MARK_GAP_MS },
      );
      this._marks.set(chatId, mark);
    }
    mark.schedule();
  }

  /**
   * The mark waiting for a chat that leaves the screen is sent now, while
   * it covers only what was seen: a message that comes later must not be
   * marked read by a mark that waited. The page hidden is the same: what
   * comes after it is not seen.
   */
  flushMarks() {
    for (const mark of this._marks.values()) mark.flush();
  }

  /** `askProfile: false` when the runtime asked already (`openPeer`). */
  async open(chatId: string, opts: { askProfile?: boolean } = {}) {
    if (opts.askProfile !== false) askProfile(chatId);
    if (this.activeId !== chatId) {
      this.flushMarks();
      forgetViewKeys();
    }
    this.activeId = chatId;
    this.messages = [];
    this.hasMore = false;
    this.loading = true;
    // A read of the window asked before this opening answers of another moment: none of them is taken.
    this._windowTaken = this._windowSeq;
    const seq = ++this._windowSeq;
    try {
      const page = await this.readPage(chatId, PAGE);
      if (this.activeId !== chatId) return;
      // A read of the window asked after this one may have been taken already: it is the newer.
      const arrived = this.withArrived(chatId, page);
      if (seq > this._windowTaken) {
        this._windowTaken = seq;
        this.messages = this.withSending(chatId, arrived);
      }
      this.hasMore = page.length === PAGE;
      this.tailTick++;
      await this.markRead(chatId);
    } finally {
      this.loading = false;
    }
  }

  async openPeer(peer: string) {
    const chat = await messengerApi.chats.open(peer);
    await this.loadChats();
    // `messenger_chat_open` asked the profile.
    await this.open(chat.id, { askProfile: false });
    refreshContacts();
    return chat;
  }

  close() {
    this.flushMarks();
    this.activeId = null;
    this.messages = [];
  }

  /** Not behind the lock: nothing of the chat is seen there (the command refuses it too). */
  async markRead(chatId: string) {
    if (lockSight.locked) return;
    const c = this.chats.find((x) => x.id === chatId);
    if (c && c.unread === 0) return;
    await messengerApi.chats.markRead(chatId);
    this.chats = this.chats.map((x) => (x.id === chatId ? { ...x, unread: 0 } : x));
  }

  /**
   * The page before the first message shown; how many it added. `force`
   * reads it even when the last page said there is no more, and in a chat
   * that shows nothing yet (then the newest page): the relays have just
   * been asked for its older history (`groups.history`, `chats.history`).
   */
  async loadOlder(force = false): Promise<number> {
    const id = this.activeId;
    if (!id || (!this.hasMore && !force) || this.loadingOlder || (this.messages.length === 0 && !force)) return 0;
    this.loadingOlder = true;
    try {
      const page = await messengerApi.chats.messages(id, this.messages[0]?.created_at, PAGE);
      if (this.activeId !== id) return 0;
      // What the events brought meanwhile (the messages the relays sent
      // come as events too) is in the window already, in its place.
      const known = new Set(this.messages.map((m) => m.id));
      const fresh = page.filter((m) => !known.has(m.id));
      this.messages = fresh.length ? [...fresh, ...this.messages].sort(byTime) : this.messages;
      this.hasMore = page.length === PAGE;
      return fresh.length;
    } finally {
      this.loadingOlder = false;
    }
  }

  /**
   * Older pages of the open chat until `messageId` is among the messages
   * (a message the list of transfers asks for may be far up), or until the
   * chat has no more, or `pages` were read. Whether it is shown now.
   */
  async reach(messageId: string, pages = Infinity): Promise<boolean> {
    const id = this.activeId;
    let read = 0;
    while (this.activeId === id && !this.messages.some((m) => m.id === messageId)) {
      if (!this.hasMore || this.messages.length === 0 || read >= pages) return false;
      // A page the scroll asked for is on its way: it is waited for.
      if (this.loadingOlder) await new Promise((r) => setTimeout(r, 50));
      else { await this.loadOlder(); read++; }
    }
    return this.activeId === id;
  }

  /**
   * Re-read the loaded window (statuses, edits, deletes). The messages that
   * did not change keep their objects, so their bubbles are not drawn again;
   * an answer older than one taken is dropped.
   */
  async reloadWindow() {
    const id = this.activeId;
    if (!id) return;
    const seq = ++this._windowSeq;
    const size = Math.max(PAGE, this.messages.length);
    const read = await this.readPage(id, size);
    if (this.activeId !== id) return;
    const arrived = this.withArrived(id, read);
    if (seq <= this._windowTaken) return;
    this._windowTaken = seq;
    const page = this.withSending(id, arrived);
    // A stored text that took the place of its bubble at the tail is not a new message there.
    const tail = this.messages[this.messages.length - 1];
    const grew = page.length > 0 && viewKey(page[page.length - 1].id) !== (tail ? viewKey(tail.id) : undefined);
    const kept = keepUnchanged(this.messages, page);
    if (kept !== this.messages) this.messages = kept;
    if (grew) this.tailTick++;
  }

  /** The newest `limit` messages of a chat; what events bring meanwhile is kept aside (`_arrived`). */
  private async readPage(chatId: string, limit: number): Promise<MessengerMessage[]> {
    if (this._reading === 0) this._arrived.clear();
    this._reading++;
    try {
      return await messengerApi.chats.messages(chatId, undefined, limit);
    } finally {
      this._reading--;
    }
  }

  /** `page` with what events brought to the chat while it was read, in order. */
  private withArrived(chatId: string, page: MessengerMessage[]): MessengerMessage[] {
    const known = new Set(page.map((m) => m.id));
    const extra = [...this._arrived.values()].filter((m) => m.chat_id === chatId && !known.has(m.id));
    if (this._reading === 0) this._arrived.clear();
    if (extra.length === 0) return page;
    return [...page, ...extra].sort(byTime);
  }

  /**
   * `page` with the texts of mine still on their way in `chatId`: the
   * runtime does not know them yet. A stored text this read brought that no
   * event told of takes the place of its own bubble here.
   */
  private withSending(chatId: string, page: MessengerMessage[]): MessengerMessage[] {
    const list = this._sending.get(chatId);
    if (!list?.length) return page;
    const ids = new Set(page.map((m) => m.id));
    const owned = new Set([...this._settled, ...list.flatMap((e) => (e.real ? [e.real.id] : []))]);
    let out = page;
    for (const e of list) {
      if (!e.real) {
        const stored = page.find((m) => !owned.has(m.id) && this.isSendOf(e, m));
        if (stored) {
          e.real = stored;
          owned.add(stored.id);
          keepViewKey(stored.id, e.key);
        } else if (!ids.has(e.key)) {
          out = insertByTime(out, e.local);
        }
      } else if (!ids.has(e.real.id)) {
        // Read before it was stored: the message the runtime gave stays.
        out = insertByTime(out, e.real);
      }
    }
    return out;
  }

  /** Whether `m`, given by the runtime, may be the stored message of the send `e`: mine, a text, the same words and answer, not older than it. */
  private isSendOf(e: Sending, m: MessengerMessage): boolean {
    return m.direction === 'out' && m.content_type === 'text' && m.chat_id === e.local.chat_id
      && m.created_at >= e.local.created_at - SENT_SLACK_SECS && sigOf(m) === e.sig;
  }

  private upsert(m: MessengerMessage) {
    if (this._reading > 0) this._arrived.set(m.id, m);
    const i = this.messages.findIndex((x) => x.id === m.id);
    if (i >= 0) {
      // The same message again (a relay sends what the window has): its bubble stays as it is.
      if (same(this.messages[i], m)) return;
      this.messages = this.messages.map((x) => (x.id === m.id ? m : x));
      return;
    }
    const next = insertByTime(this.messages, m);
    const atTail = next[next.length - 1].id === m.id;
    this.messages = next;
    if (atTail) this.tailTick++;
  }

  /** Where a message for this chat goes: the peer (with its server, of a private chat), or the group. */
  private target(chat: MessengerChat | null): string {
    const to = chatAddress(chat);
    if (!to) throw new Error("no chat");
    return to;
  }

  /**
   * `fmt`: `md` when the text is written in Markdown. The text is shown at
   * once (`sending`) and takes the stored message's place when the command
   * answers; a refused one is taken away and the refusal thrown.
   */
  async send(text: string, replyTo?: string, fmt: TextFormat | null = null) {
    const chat = this.active;
    const to = this.target(chat);
    if (!chat) throw new Error("no chat");
    const m = await this.sending(chat.id, text, replyTo ?? null, fmt, () => messengerApi.dm.sendText(to, text, replyTo, fmt));
    this.scheduleChatsRefresh();
    if (chat.kind === 'dm' && !chat.is_contact) refreshContacts();
    return m;
  }

  /** A message into a chat that need not be the open one; shown at once as `send` shows it. */
  async sendTo(chat: MessengerChat, text: string) {
    const to = this.target(chat);
    const m = await this.sending(chat.id, text, null, null, () => messengerApi.dm.sendText(to, text));
    this.scheduleChatsRefresh();
    if (chat.kind === 'dm' && !chat.is_contact) refreshContacts();
    return m;
  }

  /** A text of mine shown in `chatId` while `run` sends it; the bubble is the stored message's once it answers. */
  private async sending(chatId: string, text: string, replyTo: string | null, fmt: TextFormat | null, run: () => Promise<MessengerMessage>) {
    const e = this.showSending(chatId, text, replyTo, fmt);
    let m: MessengerMessage;
    try {
      m = await run();
    } catch (err) {
      this.settle(e, null);
      throw err;
    }
    // Emptied meanwhile (a lock, another account): the open chat takes it as it did before.
    if (!this.settle(e, m) && this.activeId === chatId) this.upsert(m);
    return m;
  }

  /** The bubble of a text on its way, as the runtime will store it: queued, my words, my quote. */
  private showSending(chatId: string, text: string, replyTo: string | null, fmt: TextFormat | null): Sending {
    const shown = this.activeId === chatId;
    const list = this._sending.get(chatId) ?? [];
    const now = Math.floor(Date.now() / 1000);
    const key = `${SENDING_PREFIX}${++this._sendSeq}`;
    // My key, as my last message here carries it: the store knows nothing of identity (a run of mine joins it all the same).
    const mine = (shown ? this.messages : []).findLast((m) => m.direction === 'out' && m.content_type !== 'system' && !isSending(m)) ?? list[list.length - 1]?.local;
    const local: MessengerMessage = {
      id: key,
      chat_id: chatId,
      direction: 'out',
      status: 'queued',
      content_type: 'text',
      text,
      sender_pubkey: mine?.sender_pubkey ?? '',
      reply_to: replyTo ? quoteOf(replyTo, shown ? this.messages.find((m) => m.id === replyTo) : undefined) : null,
      created_at: now,
      queued_at: now,
      edited_at: null,
      deleted: false,
      failure_reason: null,
      media: null,
      delivered_at: null,
      read_at: null,
      seen_by: [],
      reactions: [],
      ...(fmt ? { fmt } : {}),
    };
    const e: Sending = { key, local, sig: sendingSig(text, replyTo), real: null };
    list.push(e);
    this._sending.set(chatId, list);
    if (shown) {
      // Never into `_arrived`: a read under way must not bring it back once it is gone.
      const next = insertByTime(this.messages, local);
      const atTail = next[next.length - 1].id === key;
      this.messages = next;
      if (atTail) this.tailTick++;
    }
    return e;
  }

  /**
   * The command of the send `e` answered: `m` the stored message, `null` a
   * refusal. Whether `e` was still waiting (a reset drops them all).
   *
   * The sends of one chat with the same words and answer look alike, so
   * which bubble a stored one fills does not show: an event fills the
   * oldest waiting one, and here what is left is set right, so that every
   * stored message is shown once and every send still waiting has a bubble.
   */
  private settle(e: Sending, m: MessengerMessage | null): boolean {
    const chatId = e.local.chat_id;
    const list = this._sending.get(chatId);
    const at = list ? list.indexOf(e) : -1;
    if (!list || at < 0) return false;
    list.splice(at, 1);
    if (list.length === 0) this._sending.delete(chatId);
    if (m) this.keepSettled(m.id);
    const shown = this.activeId === chatId;
    if (m && e.real?.id === m.id) {
      if (shown) this.upsert(m);
      return true;
    }
    // This one's message filled the bubble of another send of the same words: that one waits in this one's place now.
    const other = m ? list.find((x) => x.real?.id === m.id) : undefined;
    if (other) {
      other.real = e.real;
      other.key = e.key;
      other.local = e.local;
      if (shown) this.upsert(m!);
      return true;
    }
    // Another send's message fills this one's bubble: that send's own bubble goes, its message is here.
    if (e.real) {
      const owner = list.find((x) => !x.real && x.sig === e.sig);
      if (owner) {
        owner.real = e.real;
        if (shown) this.drop(owner.key);
      }
    }
    if (!shown) return true;
    if (!m) {
      if (!e.real) this.drop(e.key);
    } else if (e.real) {
      this.upsert(m);
    } else {
      this.swapIn(e.key, m);
    }
    return true;
  }

  /** `id` is the stored message of a send that settled: no other send takes it. */
  private keepSettled(id: string) {
    this._settled.delete(id);
    this._settled.add(id);
    if (this._settled.size > SETTLED_KEPT) this._settled.delete(this._settled.values().next().value!);
  }

  /** An event brought a stored text of mine: it fills the bubble of the oldest send of the same words still waiting. */
  private claim(m: MessengerMessage): boolean {
    const list = this._sending.get(m.chat_id);
    if (!list || this._settled.has(m.id) || list.some((x) => x.real?.id === m.id)) return false;
    const shown = this.activeId === m.chat_id;
    if (shown && this.messages.some((x) => x.id === m.id)) return false;
    const e = list.find((x) => !x.real && this.isSendOf(x, m));
    if (!e) return false;
    e.real = m;
    if (shown) this.swapIn(e.key, m);
    return true;
  }

  /** `m` in the place of the bubble `key`, drawn under that key: no second scroll, no second rise. */
  private swapIn(key: string, m: MessengerMessage) {
    if (this._reading > 0) this._arrived.set(m.id, m);
    const i = this.messages.findIndex((x) => x.id === key);
    if (i < 0 || this.messages.some((x) => x.id === m.id)) {
      if (i >= 0) this.drop(key);
      this.upsert(m);
      return;
    }
    keepViewKey(m.id, key);
    this.messages = this.messages.map((x, j) => (j === i ? m : x));
  }

  private drop(id: string) {
    if (this.messages.some((x) => x.id === id)) this.messages = this.messages.filter((x) => x.id !== id);
  }

  /**
   * Messages of the open chat (`ids`) forwarded to `targets`
   * (`messenger_forward`). What a chat got shows at once when it is the
   * open one; one result per chat.
   */
  async forward(sourceChat: string, ids: string[], targets: string[], hideSender: boolean, comment: string | null) {
    const results = await messengerApi.dm.forward(sourceChat, ids, targets, hideSender, comment);
    for (const r of results) if (r.target === this.activeId) for (const m of r.sent) this.upsert(m);
    this.scheduleChatsRefresh();
    return results;
  }

  /**
   * A contact card into `chat`: mine when `pubkey` is `null` (with my phone
   * when `includePhone`), else that person's public profile. `server` (a
   * private server of mine) puts its card on my card.
   * Errors: `phone_public_group`, `card_too_large`, a relationship code.
   */
  async sendCard(chat: MessengerChat, pubkey: string | null, includePhone: boolean, server: string | null = null) {
    const m = await messengerApi.cards.send(chat.id, pubkey, includePhone, server);
    if (this.activeId === chat.id) this.upsert(m);
    this.scheduleChatsRefresh();
    return m;
  }

  /** "Add contact" on a received card; the message comes back with the person a contact. */
  async acceptCard(messageId: string) {
    const m = await messengerApi.cards.accept(messageId);
    if (m.chat_id === this.activeId) this.upsert(m);
    return m;
  }

  /**
   * Attach a local file; the placeholder appears at once. Files of one `batch` are shown together.
   * `quality`: the level a photo goes at (`sd` by default, `hd`, `full` as it is).
   */
  async sendFile(path: string, caption?: string, batch?: MessengerBatch, quality: PhotoQuality = 'sd', poster: MessengerPoster | null = null, captionFmt: TextFormat | null = null) {
    const chat = this.active;
    const to = this.target(chat);
    if (!chat) throw new Error("no chat");
    const m = await messengerApi.media.sendFile(to, path, caption, batch, quality, poster, captionFmt);
    if (this.activeId === chat.id) this.upsert(m);
    this.scheduleChatsRefresh();
    return m;
  }

  async sendRecording(rec: MessengerRecording) {
    const chat = this.active;
    const to = this.target(chat);
    if (!chat) throw new Error("no chat");
    const m = await messengerApi.media.sendRecording(to, rec);
    if (this.activeId === chat.id) this.upsert(m);
    this.scheduleChatsRefresh();
    return m;
  }

  async edit(messageId: string, text: string, fmt: TextFormat | null = null) {
    // A text on its way has no id the runtime knows (the menu offers nothing of the kind for it).
    if (isSending(messageId)) return;
    const m = await messengerApi.dm.edit(messageId, text, fmt);
    this.upsert(m);
    this.scheduleChatsRefresh();
  }

  /**
   * Puts my `emoji` on a message, or takes it back when it is already mine.
   * A refusal (`reaction_limit`, `reaction_invalid`, a relationship code)
   * is thrown for the window to explain, as a refused send is.
   */
  async react(messageId: string, emoji: string): Promise<MessengerMessage | null> {
    if (isSending(messageId)) return null;
    const m = await messengerApi.dm.react(messageId, emoji);
    if (m.chat_id === this.activeId) this.upsert(m);
    // A reaction put counts in the runtime and is the newest: first at once, then the order is read.
    if (m.reactions.some((r) => r.emoji === emoji && r.mine)) usageStore.reacted(emoji);
    return m;
  }

  async remove(messageId: string, forEveryone: boolean) {
    if (isSending(messageId)) return;
    await messengerApi.dm.delete(messageId, forEveryone);
    await this.reloadWindow();
    this.scheduleChatsRefresh();
  }

  /** Several messages deleted for me at once (the mode of choosing): the window is read again once. */
  async removeMany(ids: string[]) {
    try {
      for (const id of ids) if (!isSending(id)) await messengerApi.dm.delete(id, false);
    } finally {
      await this.reloadWindow();
      this.scheduleChatsRefresh();
    }
  }

  async retry(messageId: string) {
    if (isSending(messageId)) return;
    await messengerApi.dm.retry(messageId);
    await this.reloadWindow();
  }

  /** Relationship action on the peer of a chat. */
  async act(chatId: string, action: DmAction) {
    const chat = this.chats.find((c) => c.id === chatId);
    // A private chat's relation is its own: the peer with the chat's server.
    const peer = chat?.kind === 'dm' ? chatAddress(chat) : null;
    if (!peer) throw new Error('no chat');
    await messengerApi.dm.action(peer, action);
    await this.loadChats();
    if (this.activeId === chatId) await this.reloadWindow();
    refreshContacts();
  }

  async setPinned(chatId: string, pinned: boolean) {
    await messengerApi.chats.setPinned(chatId, pinned);
    await this.loadChats();
  }

  async setArchived(chatId: string, archived: boolean) {
    await messengerApi.chats.setArchived(chatId, archived);
    if (archived && this.activeId === chatId) this.close();
    await this.loadChats();
  }

  async setMuted(chatId: string, muted: boolean) {
    await messengerApi.chats.setMuted(chatId, muted);
    await this.loadChats();
  }

  async deleteChat(chatId: string) {
    await messengerApi.chats.delete(chatId);
    if (this.activeId === chatId) this.close();
    await this.loadChats();
  }

  /** Runtime event → state. Called by the module store. */
  handleEvent(ev: MessengerUiEvent) {
    const p = (ev.payload ?? {}) as Record<string, unknown>;
    switch (ev.name) {
      case 'dm.message': {
        const m = p.message as MessengerMessage | undefined;
        // Before the notice of the same message: a card is worded by its type there.
        if (m) this.noteTail(m);
        // A text of mine on its way, now stored: it fills its bubble, never one beside it.
        if (m && this.claim(m)) {
          this.scheduleChatsRefresh();
          break;
        }
        if (m && m.chat_id === this.activeId) {
          this.upsert(m);
          if (m.direction === 'in' && inSight()) this.markSeen(m.chat_id);
        }
        this.scheduleChatsRefresh();
        break;
      }
      case 'dm.updated':
        if (p.chat_id === this.activeId) this.scheduleWindowReload();
        this.scheduleChatsRefresh();
        break;
      case 'dm.relationship':
        if (p.chat_id === this.activeId) this.scheduleWindowReload();
        this.scheduleChatsRefresh();
        break;
      case "group.updated":
        if (p.chat_id === this.activeId) this.scheduleWindowReload();
        this.scheduleChatsRefresh();
        break;
      // A message was let through, turned down or hidden: the open window
      // shows it as the group now decides. These name the group, not the chat.
      case 'group.queue':
      case 'group.moderation':
        if (typeof p.group === 'string' && `group:${p.group}` === this.activeId) this.scheduleWindowReload();
        break;
      // Someone read up to here: the ticks of the open chat change, its place in the list does not.
      case 'chat.receipt':
        if (p.chat_id === this.activeId) this.scheduleWindowReload();
        break;
      case "group.invite":
      case "group.request":
      case 'chats.updated':
      // A request came, expired or was answered: its chat moves in or out of the list.
      case 'dm.request':
      case 'chat.read':
      case 'profile.updated':
      case 'history.synced':
        this.scheduleChatsRefresh();
        break;
    }
  }

  reset() {
    this._chatsRefresh.cancel();
    this._windowReload.cancel();
    for (const mark of this._marks.values()) mark.cancel();
    this._marks.clear();
    // What a read asked before the reset answers is of the account that was: it is not taken.
    this._chatsTaken = this._chatsSeq;
    this._windowTaken = this._windowSeq;
    // The texts on their way were of the account that was: their answers are not shown.
    this._sending.clear();
    this._settled.clear();
    forgetViewKeys();
    tileUrls.clear();
    this.chats = [];
    this.loaded = false;
    this.tailCards = {};
    this._tailsSeen.clear();
    this.openSearch = null;
    this.close();
    this.resets++;
  }
}

export const chatStore = new ChatStore();
