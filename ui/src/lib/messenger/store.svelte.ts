// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import {
  messengerApi,
  onDemoEvent,
  RELAY_STATUS_EVENT,
  RUNTIME_EVENT,
  type IdentityImportKind,
  type MessengerContact,
  type MessengerContactPatch,
  type MessengerIdentity,
  type MessengerLink,
  type MessengerProfile,
  type MessengerProfileInput,
  type CropRect,
  type MessengerManifestCheck,
  type MessengerManifestInfo,
  type MessengerRelay,
  type MessengerServersMode,
  type MessengerStatus,
  type MessengerUiEvent,
  type OwnPrivateView,
} from './api';
import { holdFirstScreen } from '$lib/core/ui/firstScreen';
import { avatarStore } from './contacts/avatars.svelte';
import { chatStore, inSight, lockSight } from './chats/chatStore.svelte';
import { focusLease } from './chats/focus.svelte';
import { transferStore } from './media/transferStore.svelte';
import { groupStore } from "./groups/groupStore.svelte";
import { nameStore } from "./groups/names.svelte";
import { linkStore } from "./content/linkStore.svelte";
import { sharedStore } from "./content/shared/sharedStore.svelte";
import { netStore } from "./net/netStore.svelte";
import { bugEvent } from './shared/bugEvent';
import { archiveStore } from "./archive/archiveStore.svelte";
import { CLOUD_EVENTS, cloudEventChanges, pqStore } from "./pq/pqStore.svelte";
import { callNodesStore } from "./net/callNodesStore.svelte";
import { usageStore } from "./shared/emoji/usageStore.svelte";
import { uiPrefs } from "./shared/uiPrefs.svelte";
import { loadDrafts, resetDrafts } from "./shared/drafts.svelte";
import { presenceStore } from "./presence/presenceStore.svelte";
import { typingStore } from "./typing/typingStore.svelte";
import { privacyStore } from "./privacy/privacyStore.svelte";
import { requestStore } from "./requests/requestStore.svelte";
import { inviteStore } from "./invites/inviteStore.svelte";
import { serverStore } from "./servers/serverStore.svelte";
import { pushSeen } from "./push/bridge";
import { callStore } from "./calls/callStore.svelte";
import { groupCallStore } from "./calls/groupCallStore.svelte";
import { callLog } from "./calls/callLog.svelte";
import { readUntil, sessionCameUp, unlockedIn } from './session';
import { clearOwed, isOwed, markOwed } from './identity/backupOwed';
import { coalesce } from './shared/coalesce';

export interface FeedEntry extends MessengerUiEvent {
  at: number;
}

const FEED_LIMIT = 50;
/** Half the runtime's 90 s lease on "the page is seen". */
const PRESENCE_LEASE_MS = 45_000;
/** After an unlock the status is read until it says the store of secrets is open: so many times, so far apart. */
const UNLOCK_READS = 10;
const UNLOCK_GAP_MS = 300;
/** Bursts of events fold into one read of the status, of the book and my profile. */
const STATUS_DELAY_MS = 1000;
const CONTACTS_DELAY_MS = 200;

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Whether the page is seen, as the runtime's presence takes it. */
const sayForeground = (visible: boolean) => messengerApi.presence.foreground(visible).catch(() => {});

/** Module-level state: whether the module exists in this build, is enabled, and who we are. */
class MessengerStore {
  status = $state<MessengerStatus | null>(null);
  identity = $state<MessengerIdentity | null>(null);
  relays = $state<MessengerRelay[]>([]);
  manifest = $state<MessengerManifestInfo | null>(null);
  /** Newest first. Runtime events (inbound DMs, ignored events, errors). */
  feed = $state<FeedEntry[]>([]);
  contacts = $state<MessengerContact[]>([]);
  ownProfile = $state<MessengerProfile | null>(null);
  /** My phone and whether my card carries it; `null` until `loadOwnPrivate`. Never published. */
  ownPrivate = $state<OwnPrivateView | null>(null);
  /** Phones contacts sent me in their own cards, by hex key, as far as asked (`contactPhone`). */
  contactPhones = $state<Record<string, string | null>>({});
  private phonesAsked = new Set<string>();
  /**
   * One-time encrypted backup of a freshly created key, until the user confirms it is saved; with what the protection needs
   * of it then: the generation and the mark of the protection key it carries, which name it when it is said to be kept.
   */
  pendingBackup = $state<{ npub: string; ncryptsec: string; pubkey?: string; pqGeneration?: number | null; pqMark?: string | null } | null>(null);
  /**
   * The account whose new key's copy was shown and never said to be kept: the app closed on it (F1 of the second QA of
   * 2026-12-10). Kept on this device (identity/backupOwed.ts) and read with the identity.
   */
  private owedFor = $state<string | null>(null);
  loaded = $state(false);
  loading = $state(false);
  private _promise: Promise<void> | null = null;
  /** The first read of the list of chats by `refresh` (the first screen waits for it). */
  private _chatsRead: Promise<void> | null = null;
  private _unlisten: (() => void)[] = [];

  /** Show the nav entry only when compiled, enabled and the runtime started. */
  get visible(): boolean {
    const s = this.status;
    return !!s && s.compiled && s.enabled && s.runtime !== null;
  }

  /** Unread messages in chats that are not archived, and the missed calls not seen yet (navigation badge). */
  get unread(): number {
    return this.visible ? chatStore.totalUnread + callLog.missed : 0;
  }

  get compiled(): boolean {
    return this.status?.compiled ?? false;
  }

  get secretsUnlocked(): boolean {
    return this.status?.runtime?.secrets_unlocked ?? false;
  }

  get serversMode(): MessengerServersMode | null {
    return this.status?.runtime?.servers_mode ?? null;
  }

  /**
   * The copy of the key of this account is owed: made with it at its first start, never said to be kept, and no longer
   * on the screen (the app closed on it). The first start opens again at the account, where a new copy is made
   * (`remakeBackup`), and the screen of the protection waits; the account is not whole until then.
   */
  get backupOwed(): boolean {
    return !!this.identity && !this.pendingBackup && this.owedFor === this.identity.pubkey;
  }

  /** Keys first (with a copy said to be kept), then whose servers: until both, the module shows the onboarding. */
  get needsOnboarding(): boolean {
    return !!this.status?.runtime && (!this.identity || !!this.pendingBackup || this.backupOwed || !this.serversMode);
  }

  async ensureLoaded() {
    if (this.loaded) return;
    if (this._promise) return this._promise;
    this._promise = this.refresh().finally(() => { this._promise = null; });
    // The first screen of the app shows the list read, not an empty one that fills (core/firstScreen).
    holdFirstScreen(this._promise.then(() => this._chatsRead));
    return this._promise;
  }

  async refresh() {
    this.loading = true;
    try {
      this.takeStatus(await messengerApi.status());
      if (this.visible) {
        const [identity, relays, manifest, contacts, ownProfile] = await Promise.all([
          messengerApi.identity.get(),
          messengerApi.relays.list(),
          messengerApi.relays.manifestInfo(),
          messengerApi.contacts.list().catch(() => [] as MessengerContact[]),
          messengerApi.profiles.ownGet().catch(() => null),
        ]);
        this.owedFor = identity && isOwed(identity.pubkey) ? identity.pubkey : null;
        this.identity = identity;
        this.relays = relays;
        this.manifest = manifest;
        this.contacts = contacts;
        this.ownProfile = ownProfile;
        if (identity) {
          this._chatsRead = chatStore.loadChats().catch(() => {});
          // The row of requests above the chats shows their count.
          requestStore.load().catch(() => {});
          groupStore.load().catch(() => {});
          // My private servers: the label of a chat on one names it.
          serverStore.load().catch(() => {});
          // Whether a bridge is offered shows above the chats, not only in settings.
          netStore.load().catch(() => {});
          // The restore of the archive under way, its size and months: the banner, the card.
          archiveStore.load().catch(() => {});
          // The protection of the account: the mandatory screen, the strip of an unconfirmed device, the marks.
          pqStore.load(identity.pubkey).catch(() => {});
          // Popular emoji come from every device of mine: reactions and the picker start from them.
          usageStore.load().catch(() => {});
          // How wide I made the panes, the same on every computer of mine.
          uiPrefs.load().catch(() => {});
          // The unsent text of each chat, kept on this device.
          loadDrafts().catch(() => {});
          // Who of my contacts is online; the clock of "last seen" starts with it.
          presenceStore.load().catch(() => {});
          presenceStore.start();
          // A call under way (the phone's Answer may have started the app for it), the policy, the nodes.
          callStore.load().catch(() => {});
          // The room of a group call I am in (a page that came back finds it).
          groupCallStore.load().catch(() => {});
          // The count of missed calls on the section «Звонки».
          callLog.refreshMissed().catch(() => {});
          // Events must flow as soon as the module is visible, not only
          // while its page is open (unread badge, statuses).
          this.startListeners().catch(() => {});
        }
      } else {
        this.identity = null;
        this.owedFor = null;
        this.relays = [];
        this.manifest = null;
        this.contacts = [];
        this.ownProfile = null;
        this.ownPrivate = null;
        this.contactPhones = {};
        this.phonesAsked.clear();
        avatarStore.reset();
        chatStore.reset();
        requestStore.reset();
        inviteStore.reset();
        groupStore.reset();
        linkStore.reset();
        sharedStore.reset();
        netStore.reset();
        archiveStore.reset();
        pqStore.reset();
        callNodesStore.reset();
        usageStore.reset();
        uiPrefs.reset();
        resetDrafts();
        presenceStore.reset();
        typingStore.reset();
        transferStore.reset();
        callStore.reset();
        groupCallStore.reset();
        callLog.reset();
        serverStore.reset();
      }
      this.loaded = true;
    } finally {
      this.loading = false;
    }
  }

  /**
   * The module was switched off: the runtime is gone, and what the store
   * showed of it goes too. The next start loads again.
   */
  stop() {
    for (const unlisten of this._unlisten) unlisten();
    this._unlisten = [];
    this._statusRefresh.cancel();
    this._contactsRefresh.cancel();
    // A read of the book under way answers of the module that was: it is not taken.
    this._contactsTaken = this._ownTaken = this._contactsSeq;
    this.status = null;
    this.identity = null;
    this.owedFor = null;
    this.relays = [];
    this.manifest = null;
    this.contacts = [];
    this.ownProfile = null;
    this.ownPrivate = null;
    this.contactPhones = {};
    this.phonesAsked.clear();
    this.feed = [];
    avatarStore.reset();
    this.loaded = false;
    chatStore.reset();
    requestStore.reset();
    inviteStore.reset();
    groupStore.reset();
    linkStore.reset();
    sharedStore.reset();
    netStore.reset();
    pqStore.reset();
    callNodesStore.reset();
    usageStore.reset();
    uiPrefs.reset();
    resetDrafts();
    presenceStore.reset();
    typingStore.reset();
    transferStore.reset();
    callStore.reset();
    groupCallStore.reset();
    callLog.reset();
  }

  /** Subscribe to relay-state and runtime event pushes. Idempotent. */
  async startListeners() {
    if (this._unlisten.length) return;
    if (!isTauri) {
      // The browser preview plays its file transfers (api.ts).
      this._unlisten.push(onDemoEvent((ev) => {
        chatStore.handleEvent(ev);
        transferStore.handleEvent(ev);
        callStore.handleEvent(ev);
        groupCallStore.handleEvent(ev);
        callLog.handleEvent(ev);
        requestStore.handleEvent(ev);
        inviteStore.handleEvent(ev);
        groupStore.handleEvent(ev);
        archiveStore.handleEvent(ev);
        pqStore.handleEvent(ev);
      }));
      return;
    }
    const { listen } = await import('@tauri-apps/api/event');
    this._unlisten.push(
      await listen<MessengerRelay[]>(RELAY_STATUS_EVENT, (e) => {
        const wasOffline = !this.relays.some((r) => r.state === 'connected');
        this.relays = e.payload;
        if (wasOffline && this.relays.some((r) => r.state === 'connected')) nameStore.reconnected();
        this.scheduleStatusRefresh();
      }),
      await listen<MessengerUiEvent>(RUNTIME_EVENT, (e) => {
        chatStore.handleEvent(e.payload);
        transferStore.handleEvent(e.payload);
        groupStore.handleEvent(e.payload);
        linkStore.handleEvent(e.payload);
        sharedStore.handleEvent(e.payload);
        netStore.handleEvent(e.payload);
        archiveStore.handleEvent(e.payload);
        pqStore.handleEvent(e.payload);
        usageStore.handleEvent(e.payload);
        uiPrefs.handleEvent(e.payload);
        presenceStore.handleEvent(e.payload);
        typingStore.handleEvent(e.payload);
        privacyStore.handleEvent(e.payload);
        requestStore.handleEvent(e.payload);
        bugEvent(e.payload);
        inviteStore.handleEvent(e.payload);
        serverStore.handleEvent(e.payload);
        avatarStore.handleEvent(e.payload);
        callStore.handleEvent(e.payload);
        groupCallStore.handleEvent(e.payload);
        callLog.handleEvent(e.payload);
        this.handleProfileEvent(e.payload);
        // Many a second while a file moves or a peer speaks, again and again while a bot writes: not for the feed.
        if (e.payload.name === 'transfer.progress' || e.payload.name === 'archive.progress' || e.payload.name === 'call.level' || e.payload.name === 'group_call.level') return;
        if (e.payload.name === 'dm.typing' || e.payload.name === 'group.typing') return;
        this.feed = [{ ...e.payload, at: Date.now() }, ...this.feed].slice(0, FEED_LIMIT);
        if (e.payload.name === 'dm.message' || e.payload.name === 'history.synced') this.scheduleStatusRefresh();
        if (e.payload.name === 'link') {
          // The dot changes at once; the rest of the status follows.
          const link = (e.payload.payload as { state?: MessengerLink } | null)?.state;
          if (link && this.status?.runtime) this.status = { ...this.status, runtime: { ...this.status.runtime, link } };
          this.scheduleStatusRefresh();
        }
        if (e.payload.name === 'chat.read') {
          // Read on another device of mine: the phone's notification of it goes too.
          const chatId = (e.payload.payload as { chat_id?: string } | null)?.chat_id;
          if (chatId) pushSeen(chatId);
        }
        if (e.payload.name === "profile.updated") {
          const pk = (e.payload.payload as { pubkey?: string } | null)?.pubkey;
          if (pk) nameStore.refresh(pk);
        }
        // `contacts.updated`: the book changed without this page asking
        // (another device of mine approved someone, a request from a chat).
        if (e.payload.name === 'profile.updated' || e.payload.name === 'follows.updated' || e.payload.name === 'contacts.updated') {
          this.scheduleContactsRefresh();
        }
      }),
    );
    this._unlisten.push(
      await listen('lock://locked', () => this.lockChanged(true)),
      await listen('lock://unlocked', () => this.lockChanged(false)),
    );
    // Veydan Cloud turned on or off, the account restored by its 12 words: whether it has Cloud is read again (R1 of
    // the second QA of 2026-12-10), so the row of the words and the words of the screen of the protection follow it.
    for (const name of CLOUD_EVENTS) {
      this._unlisten.push(await listen(name, (e) => {
        if (cloudEventChanges(name, e.payload)) pqStore.readCloud().catch(() => {});
      }));
    }
    this._unlisten.push(this.leaseForeground(), focusLease());
    // What came while the listeners were being set up told nobody: my own profile above all, which a device the
    // account was just brought to hears in the first moments of its session (F15 of the QA of 2026-12-10).
    this.refreshContacts().catch(() => {});
  }

  /**
   * Behind the lock nothing of the chats is seen: the open chat closes, so
   * what comes in it is not marked read, and the page says it is not in
   * sight. The lock opened, the page says it is seen again and the list and
   * the requests are read anew: their commands answered `vault_locked`
   * meanwhile.
   */
  lockChanged(locked: boolean) {
    lockSight.locked = locked;
    if (locked) chatStore.close();
    else {
      chatStore.scheduleChatsRefresh();
      requestStore.scheduleReload();
      void this.afterUnlock();
    }
    void sayForeground(inSight());
  }

  /**
   * The lock opened (F14 of the QA of 2026-12-10): the status is read at once, until it says the store of secrets is
   * open — that read starts the session too — so «unlock the app» and the buttons of the key go with the lock, not a
   * minute later; then what was read behind it is read again: my own profile and the protection.
   */
  private async afterUnlock() {
    const status = await readUntil(() => messengerApi.status(), unlockedIn, UNLOCK_READS, UNLOCK_GAP_MS);
    if (status) this.takeStatus(status);
    if (!this.identity) return;
    this.refreshContacts().catch(() => {});
    pqStore.reload().catch(() => {});
    // Read behind the lock, whether the account has Cloud said no (R1 of the second QA of 2026-12-10).
    pqStore.readCloud().catch(() => {});
  }

  /**
   * Every status read goes through here. The session coming up is told by it (F15 of the QA of 2026-12-10): what needs
   * a session answered nothing before — my own profile above all, whose name the other devices of the account showed
   * as «no name yet» — and is read again now.
   */
  private takeStatus(status: MessengerStatus) {
    const came = sessionCameUp(this.status, status);
    this.status = status;
    if (came && this.identity) {
      messengerApi.profiles.ownGet().then((p) => { if (p) this.ownProfile = p; }).catch(() => {});
      pqStore.reload().catch(() => {});
      pqStore.readCloud().catch(() => {});
    }
  }

  /**
   * The runtime beats presence only while the page is seen. `true` is a
   * lease of 90 s, said again every 45 s, so a page that died without a
   * word stops the heartbeat by itself; hiding says `false` at once.
   * Behind the lock the page is not seen (`inSight`). Returns what undoes it.
   */
  private leaseForeground(): () => void {
    const onChange = () => {
      // The page hidden: the mark that waited goes now, for what was seen (`chatStore.flushMarks`).
      if (document.visibilityState === 'hidden') chatStore.flushMarks();
      sayForeground(inSight());
    };
    document.addEventListener('visibilitychange', onChange);
    sayForeground(inSight());
    const timer = setInterval(() => { if (inSight()) sayForeground(true); }, PRESENCE_LEASE_MS);
    return () => {
      document.removeEventListener('visibilitychange', onChange);
      clearInterval(timer);
    };
  }

  /** One read of the status at a time, one more after it (shared/coalesce): the command is not cheap. */
  private _statusRefresh = coalesce(
    () => messengerApi.status().then((s) => this.takeStatus(s)),
    { delay: STATUS_DELAY_MS },
  );
  private _contactsRefresh = coalesce(() => this.refreshContacts(), { delay: CONTACTS_DELAY_MS });
  /** The reads of `refreshContacts` are numbered: an older answer never lays over a newer one taken. */
  private _contactsSeq = 0;
  private _contactsTaken = 0;
  private _ownTaken = 0;

  /** Status for the header dot and diagnostics; bursts collapse into one call. */
  scheduleStatusRefresh() {
    this._statusRefresh.schedule();
  }

  /** The book and my profile read again after events, a burst of them once. */
  scheduleContactsRefresh() {
    this._contactsRefresh.schedule();
  }

  /** The book and my own profile, each kept as soon as it is read: one that fails does not hold back the other (F15). */
  async refreshContacts() {
    const seq = ++this._contactsSeq;
    const [contacts, ownProfile] = await Promise.allSettled([messengerApi.contacts.list(), messengerApi.profiles.ownGet()]);
    if (contacts.status === 'fulfilled' && seq > this._contactsTaken) {
      this._contactsTaken = seq;
      this.contacts = contacts.value;
    }
    if (ownProfile.status === 'fulfilled' && seq > this._ownTaken) {
      this._ownTaken = seq;
      this.ownProfile = ownProfile.value;
    }
    if (contacts.status === 'rejected') throw contacts.reason;
    if (ownProfile.status === 'rejected') throw ownProfile.reason;
  }

  async addContact(key: string, nickname?: string) {
    const c = await messengerApi.contacts.add(key, nickname);
    await this.refreshContacts();
    return c;
  }

  async updateContact(pubkey: string, patch: MessengerContactPatch) {
    await messengerApi.contacts.update(pubkey, patch);
    await this.refreshContacts();
  }

  async removeContact(pubkey: string) {
    await messengerApi.contacts.remove(pubkey);
    await this.refreshContacts();
  }

  async setFollowed(pubkey: string, followed: boolean) {
    await messengerApi.contacts.setFollowed(pubkey, followed);
    await this.refreshContacts();
  }

  async requestProfile(pubkey: string) {
    await messengerApi.profiles.request(pubkey);
  }

  async verifyNip05(pubkey: string) {
    const ok = await messengerApi.profiles.verifyNip05(pubkey);
    await this.refreshContacts();
    return ok;
  }

  async saveOwnProfile(input: MessengerProfileInput) {
    this.ownProfile = await messengerApi.profiles.ownSet(input);
    return this.ownProfile;
  }

  /** Cropped picture (token of `messengerApi.avatar.prepare`) → my avatar, published. */
  async setAvatar(token: string, rect: CropRect) {
    this.ownProfile = await messengerApi.avatar.set(token, rect);
    return this.ownProfile;
  }

  async removeAvatar() {
    this.ownProfile = await messengerApi.avatar.remove();
    return this.ownProfile;
  }

  async loadOwnPrivate() {
    this.ownPrivate = await messengerApi.ownPrivate.get();
    return this.ownPrivate;
  }

  /** Error: `phone_invalid`. */
  async saveOwnPrivate(phone: string | null, sharePhone: boolean) {
    this.ownPrivate = await messengerApi.ownPrivate.set(phone, sharePhone);
    return this.ownPrivate;
  }

  /**
   * The phone `pubkey` sent me in its own card: `undefined` until known,
   * then kept fresh by `contact_private.updated`. Reading it asks once.
   */
  contactPhone(pubkey: string): string | null | undefined {
    if (!this.phonesAsked.has(pubkey)) {
      this.phonesAsked.add(pubkey);
      queueMicrotask(() => this.loadContactPhone(pubkey).catch(() => {}));
    }
    return this.contactPhones[pubkey];
  }

  async loadContactPhone(pubkey: string) {
    const v = await messengerApi.contactPrivate.get(pubkey);
    this.contactPhones[v.pubkey] = v.phone;
    if (v.pubkey !== pubkey) this.contactPhones[pubkey] = v.phone;
    return v.phone;
  }

  /** Private parts changed on another device of mine, or a card was accepted. */
  private handleProfileEvent(ev: MessengerUiEvent) {
    if (ev.name === 'own_private.updated' && this.ownPrivate) this.loadOwnPrivate().catch(() => {});
    if (ev.name === 'contact_private.updated') {
      const pk = (ev.payload as { pubkey?: string } | null)?.pubkey;
      if (pk && pk in this.contactPhones) this.loadContactPhone(pk).catch(() => {});
    }
  }

  clearFeed() {
    this.feed = [];
  }

  async sendTextDm(to: string, text: string) {
    return (await messengerApi.dm.sendText(to, text)).id;
  }

  async refreshRelays() {
    const [relays, manifest] = await Promise.all([messengerApi.relays.list(), messengerApi.relays.manifestInfo()]);
    this.relays = relays;
    this.manifest = manifest;
  }

  async addRelay(url: string, apiKey?: string) {
    await messengerApi.relays.add(url, apiKey);
    await this.refreshRelays();
  }

  async removeRelay(url: string) {
    await messengerApi.relays.remove(url);
    await this.refreshRelays();
  }

  async setRelayEnabled(url: string, enabled: boolean) {
    await messengerApi.relays.setEnabled(url, enabled);
    await this.refreshRelays();
  }

  async setSilent(enabled: boolean) {
    await messengerApi.relays.setSilent(enabled);
    await this.refresh();
  }

  async setRegion(region: string) {
    await messengerApi.relays.setRegion(region);
    await this.refresh();
  }

  /** The project's servers: its signed manifest, or the built-in one. */
  async useVeydanServers(): Promise<MessengerManifestCheck> {
    const check = await messengerApi.relays.useVeydan();
    await this.refresh();
    return check;
  }

  /** Only the user's servers; the project is never asked for anything. */
  async useOwnServers() {
    await messengerApi.relays.useOwn();
    await this.refresh();
  }

  async refreshManifest(): Promise<MessengerManifestCheck | null> {
    const check = await messengerApi.relays.refreshManifest();
    await this.refresh();
    return check;
  }

  async createIdentity(password: string) {
    const created = await messengerApi.identity.create(password);
    // Owed until the person says it is kept: an app closed before that comes back to it at the next start.
    markOwed(created.identity.pubkey);
    this.owedFor = created.identity.pubkey;
    this.pendingBackup = {
      npub: created.identity.npub,
      ncryptsec: created.ncryptsec,
      pubkey: created.identity.pubkey,
      pqGeneration: created.pq_generation ?? null,
      pqMark: created.pq_mark ?? null,
    };
    this.identity = created.identity;
    await this.refresh();
    return created;
  }

  /**
   * The person kept the backup of the new key. One that carries the protection key is the copy the screen of the
   * protection asks for, and a new account has no other device to confirm: that screen is dealt with for it (F1 of the
   * QA of 2026-12-10, pq-plan D38). It counts as a copy from this word on, and not before (№1 of the review of
   * 2026-12-12): the word is given to the messenger by the generation and the mark the backup was made with
   * (`pq.backupKept`), and the screen is dealt with only once it took it — a word it refused (the protection key changed
   * meanwhile) leaves the screen to ask for a copy.
   */
  async ackBackup() {
    const kept = this.pendingBackup;
    if (kept?.pubkey && kept.pqGeneration) {
      try {
        await pqStore.keepLine({ generation: kept.pqGeneration, mark: kept.pqMark ?? null });
        pqStore.doneAt(kept.pubkey, kept.pqGeneration);
      } catch {
        /* Not counted: the screen of the protection asks for a copy of the key of now. */
      }
    }
    if (this.pendingBackup === kept) this.pendingBackup = null;
    clearOwed(kept?.pubkey);
    if (kept?.pubkey === this.owedFor) this.owedFor = null;
  }

  /**
   * The copy of the key, made again where the app closed before the person said the first one was kept (F1 of the
   * second QA of 2026-12-10): a new password, a new backup, shown as at the first start (`pendingBackup`) and kept by
   * the same «I have saved it» (`ackBackup`). With the protection key this device holds it carries that one too, named as
   * the making named it, and the screen of the protection is dealt with for it as for a new account.
   */
  async remakeBackup(password: string) {
    const identity = this.identity;
    if (!identity) return;
    const made = await messengerApi.identity.export(password);
    this.pendingBackup = {
      npub: identity.npub,
      ncryptsec: made.line,
      pubkey: identity.pubkey,
      pqGeneration: made.generation > 0 ? made.generation : null,
      pqMark: made.mark,
    };
  }

  async importIdentity(kind: IdentityImportKind, secret: string, password?: string) {
    this.identity = await messengerApi.identity.import(kind, secret, password);
    await this.refresh();
    return this.identity;
  }


  /** `force`: removed though the last sync of the account did not end (`sync_account_unsynced`). */
  async deleteIdentity(force = false) {
    const gone = this.identity?.pubkey;
    await messengerApi.identity.delete(force);
    clearOwed(gone);
    this.owedFor = null;
    this.identity = null;
    await this.refresh();
  }
}

export const messengerStore = new MessengerStore();
