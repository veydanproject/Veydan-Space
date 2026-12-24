<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { toast } from '$lib/core/ui/toast.svelte';
  import { onDestroy, onMount, tick, untrack, type Snippet } from 'svelte';
  import { t, locale, localeTag, countKey } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import ContextMenu, { type MenuEntry } from '$lib/core/ui/ContextMenu.svelte';
  import Avatar from '../contacts/Avatar.svelte';
  import BotLabel from '../contacts/BotLabel.svelte';
  import MessageBubble from './MessageBubble.svelte';
  import AlbumBubble from './AlbumBubble.svelte';
  import QuickReactions from './QuickReactions.svelte';
  import { reactionTarget, reactionAllowed } from './quick-reactions';
  import { canEdit, editTarget, lastEditable as lastOfMine } from './editable';
  import Timeline from '../content/Timeline.svelte';
  import type { TimelineItem } from '../content/types';
  import { tint } from '../shared/tint';
  import Composer from './Composer.svelte';
  import RelationBanner from './RelationBanner.svelte';
  import MediaBubble from '../media/MediaBubble.svelte';
  import AttachButton, { type AttachOptions } from '../media/AttachButton.svelte';
  import PhotoQualityPicker from '../media/PhotoQualityPicker.svelte';
  import { levelOf, qualityApplies } from '../media/photoQuality';
  import { QualityChoice } from '../media/qualityChoice.svelte';
  import { planLabel } from '../media/videoPlan';
  import { videoPlans } from '../media/videoPlans.svelte';
  import { pathsToForget, photoAskedAt, photoLabel } from '../media/photoPlan';
  import { photoPlans } from '../media/photoPlans.svelte';
  import MediaViewer from '../media/MediaViewer.svelte';
  import { viewer, type ViewerItem } from '../media/viewer.svelte';
  import { editable, editPicture, messageSource, replaceByKey } from '../media/edit';
  import type { MessengerPicked, MessengerPoster, MessengerRecording, TextFormat } from "../api";
  import { posterUrl, videoPoster } from '../media/poster';
  import { chatStore } from '../chats/chatStore.svelte';
  import { act as chatAct } from '../chats/act';
  import { messengerStore } from '../store.svelte';
  import { confirmStore } from '../shared/confirm.svelte';
  import { reportStore, type ReportTarget } from '../shared/report.svelte';
  import { onKeyboard } from '../shared/keyboard';
  import { onPhone } from '../shared/phone';
  import { dismissKeyboard } from '$lib/core/ui/ios-dismiss';
  import { nameStore } from '../groups/names.svelte';
  import { presenceStore } from '../presence/presenceStore.svelte';
  import { typingStore } from '../typing/typingStore.svelte';
  import TypingLine from '../typing/TypingLine.svelte';
  import { dmErrorCode, isTauriHost, messengerError, MAX_PASTE_BYTES, MAX_SEND_BYTES, mediaErrorCode, messengerApi, type DmAction, type MessengerChat, type MessengerMessage, type SearchCursor } from '../api';
  import { classifyPaste, clipboardPicture, RECEIVED_CONTENT } from '../media/clipboard';
  import { mediaErrorText, tooLargeName } from '../media/errors';
  import { pqStore } from '../pq/pqStore.svelte';
  import { pqWaits } from '../pq/codes';
  import { quietChanges } from '../pq/safety';
  import { editKeeping, replyKeeping, watchHeard, watchRefused, watchStart, withKeyLines, keyLinePeer, KEY_LINE_TEXT, type WordWatch } from '../pq/logic';
  import { withoutEarlierError } from './earlierError';
  import PqMark from '../pq/PqMark.svelte';
  import { groupStore } from '../groups/groupStore.svelte';
  import { bytes } from '../shared/format';
  import TransfersChip from './TransfersChip.svelte';
  import { transferStore } from '../media/transferStore.svelte';
  import ServerLabel from '../servers/ServerLabel.svelte';
  import { serverStore } from '../servers/serverStore.svelte';
  import { privateInvite } from '../servers/privateInvite.svelte';
  import ForwardDialog from '../content/ForwardDialog.svelte';
  import SelectTextDialog from '../content/SelectTextDialog.svelte';
  import { hasText } from './selectable';
  import { buildTimeline } from '../content/timeline';
  import { isSending } from '../chats/sending';
  import { holdBack } from '$lib/core/ui/sheetBack';
  import ArchiveEarlier from '../archive/ArchiveEarlier.svelte';
  import { askRounds, GROUP_EMPTY_END, relaysUnreached, windowsEmpty } from './askServer';
  import { archiveStore } from '../archive/archiveStore.svelte';
  import { scopeOfChat } from '../archive/archive';
  import { addUnits, chosenText, forwardable, MAX_FORWARD_MESSAGES, selectUnits, toggleUnit, unitRange, type Unit } from './select';
  import { shareStore } from '../share/shareStore.svelte';
  import type { IncomingShare } from '$lib/core/module';

  interface Props {
    chat: MessengerChat;
    onback?: () => void;
    actions?: Snippet;
    banner?: Snippet;
    /** Replaces the composer when the chat cannot be written to. */
    footer?: Snippet;
    /** Replaces the line under the title (a group: how many members). */
    subtitle?: Snippet;
    /** Chats of many: who wrote a message. */
    author?: (pubkey: string) => string;
    /** Text of a system line, when it is not about the relationship. */
    systemText?: (m: MessengerMessage) => string | null;
    /** Entries of the chat menu that replace the relationship ones. */
    chatEntries?: MenuEntry[];
    /** Entries of the chat menu put before all others. */
    leadEntries?: MenuEntry[];
    /** What waits for the team (a group: the queue and the requests), one count on ⋮; its rows are in the menu. */
    menuCount?: number;
    /** The chat menu as a channel's: roomy, this wide in px (a group). */
    menuWidth?: number;
    /**
     * Entries of a message's menu the chat adds (a group: what its
     * moderators do), put before the ways to delete it.
     */
    extraEntries?: (m: MessengerMessage) => MenuEntry[];
    /** May this message of someone else be removed for everyone? */
    canModerate?: (m: MessengerMessage) => boolean;
    /** The relays may hold messages older than the window read (a group I am in): offer to ask for them. */
    moreHistory?: boolean;
    /** Explains refusals this window does not know. */
    explainError?: (e: unknown) => string | null;
    ontitle?: () => void;
  }
  let { chat, onback, actions, banner, footer, subtitle, author, systemText, chatEntries, leadEntries, menuCount = 0, menuWidth, extraEntries, canModerate, moreHistory = false, explainError, ontitle }: Props = $props();
  const isGroup = $derived(chat.kind === "group");
  const canAttach = $derived(chat.mode === "full_chat" || chat.mode === "group");
  /** A phone screen: its back is a chevron, its header the bar colour, no keyboard on its own. */
  const phone = onPhone();

  let scroller = $state<HTMLDivElement | null>(null);
  let content = $state<HTMLDivElement | null>(null);
  let replyTo = $state<MessengerMessage | null>(null);
  /**
   * Whether a message can be answered: an upload on its way is swapped for a message with another id (a quote of it
   * would point at nothing), a card of the bot has no words of its own, and a message under review is seen by its author
   * and the moderators alone (an answer would quote what the others never got).
   */
  const canReply = (m: MessengerMessage) => !m.deleted && chat.can_send && !m.bot_card && !m.id.startsWith('local:') && m.status !== 'uploading' && m.status !== 'paused' && m.review !== 'pending';
  const answer = (m: MessengerMessage) => { editing = null; replyTo = m; };
  let editing = $state<MessengerMessage | null>(null);
  let error = $state('');
  // The relays have not said whether a key is there: the text stays in the field and nothing goes by itself;
  // `pq.peer_word` says that it can go now (pq/pqStore.svelte.ts).
  let watch = $state<WordWatch>(watchStart(0));
  const wordCame = $derived(watch.came);
  /** What was refused: a message (its text is in the field: «send it again») or an act with no text (a reaction: «you can try again»). */
  let refusedText = $state(true);
  const wordPeer = $derived(chat.peer_pubkey ?? '');
  const wordsHeard = $derived(pqStore.peerWords[wordPeer] ?? 0);
  $effect(() => {
    const n = wordsHeard;
    const next = watchHeard(untrack(() => watch), n);
    if (next === untrack(() => watch)) return;
    watch = next;
    if (next.came) error = '';
  });
  // Another chat starts with nothing waiting.
  $effect(() => { void chat.id; untrack(() => { watch = watchStart(pqStore.peerWords[chat.peer_pubkey ?? ''] ?? 0); }); });
  const pqGroupId = $derived(isGroup && chat.id.startsWith('group:') ? chat.id.slice(6) : '');
  const pqGroup = $derived(pqGroupId ? groupStore.byChat(chat.id) : null);
  /** The lines «the protection key changed» of a chat with a person: read when it opens, one more for each `pq.key_changed`; never in a group. */
  const keyPeer = $derived(keyLinePeer(chat));
  $effect(() => { const peer = keyPeer; if (peer) void pqStore.loadKeyChanges(peer); });
  /** The person as the warning of a check that no longer stands reads them (KeyChangedBanner, in DmChat): while it is up, the lines of the changes it tells are not drawn (№26 of the review of 2026-12-12). */
  const keyView = $derived(keyPeer && !chat.bot && keyPeer !== messengerStore.identity?.pubkey ? pqStore.peerView(keyPeer) : null);
  const timelineMessages = $derived(keyPeer ? withKeyLines(chat.id, chatStore.messages, quietChanges(pqStore.keyChanges[keyPeer] ?? [], keyView), chatStore.hasMore) : chatStore.messages);
  const pqMark = $derived(isGroup ? (pqGroupId ? pqStore.groupMark(pqGroupId) : null) : pqStore.chatMark(chat.peer_pubkey));
  /** A private group I am in, by what `group.pq` told; a public one never. */
  const pqApplies = $derived(isGroup ? pqGroup?.kind !== 'public' && pqStore.groupApplies[pqGroupId] !== false : true);
  /** The chat carries the mark: a message sealed without the layer in it is the one a quiet sign is for. */
  const pqMarked = $derived(!!pqMark?.shown && pqApplies);
  /** The safety code of the person is checked and still the code of now: the tooltip of the mark says so (plan 7а). */
  const pqVerified = $derived(!isGroup && !chat.bot && !!chat.peer_pubkey && chat.peer_pubkey !== messengerStore.identity?.pubkey && !!pqStore.peerView(chat.peer_pubkey)?.verified_at);
  let atBottom = $state(true);
  /** New messages from the others that came while the reader was up the conversation. */
  let unseen = $state(0);
  let lastSeenId = '';
  $effect(() => {
    const list = chatStore.messages;
    const last = list[list.length - 1];
    if (!last) return;
    if (atBottom || !lastSeenId) { lastSeenId = last.id; unseen = 0; return; }
    if (last.id === lastSeenId) return;
    const from = list.findIndex((m) => m.id === lastSeenId);
    const fresh = from < 0 ? [last] : list.slice(from + 1);
    unseen += fresh.filter((m) => m.direction === 'in' && m.content_type !== 'system').length;
    lastSeenId = last.id;
  });
  let highlighted = $state<string | null>(null);
  /**
   * `m`: the message pressed, what the items act on. `target`: what a reaction from the menu lands on (an album's last part).
   * `caption`: what Edit changes (an album's part that carries its caption).
   */
  let menu = $state<{ open: boolean; x: number; y: number; over?: number; m: MessengerMessage | null; target: MessengerMessage | null; caption: MessengerMessage | null; album: MessengerMessage[] | null }>({ open: false, x: 0, y: 0, m: null, target: null, caption: null, album: null });
  /** The menu of a message shows the whole emoji picker instead of the quick strip. */
  let menuMore = $state(false);
  /** A computer: the reactions alone, over the hovered message's «Реакция» button. */
  let menuReact = $state(false);
  let chatMenu = $state<{ open: boolean; x: number; y: number }>({ open: false, x: 0, y: 0 });
  /** Who in a group read a message of mine: opened from its menu, where that menu was. */
  let seen = $state<{ open: boolean; x: number; y: number; who: string[] }>({ open: false, x: 0, y: 0, who: [] });
  let acting = $state(false);

  // A promise, as the dot: shown as connected until the runtime takes it
  // back after a while without relays.
  const link = $derived(messengerStore.status?.runtime?.link ?? 'ok');
  /** The relays can be asked: the link is up and they are not silenced (the link says «ok» while they are, being quiet on purpose). */
  const linked = $derived(link === 'ok' && !messengerStore.manifest?.silent_mode);
  const sessionActive = $derived(!!messengerStore.status?.runtime?.session_active);
  // A DM's peer: online now, or when last seen; nothing for groups or when unknown.
  const presence = $derived(chat.kind === 'dm' ? presenceStore.status(chat.peer_pubkey) : null);
  const presenceText = $derived(chat.kind === 'dm' ? presenceStore.label(chat.peer_pubkey) : null);
  // A phone says this chat's transfers under the name while there are any (TransfersChip).
  const transfers = $derived.by(() => { const c = transferStore.countsOf(chat.id); return c.up + c.down + c.failed > 0; });
  onMount(() => { transferStore.load(); });
  // A DM's peer writing (a bot says it): «печатает…» stands in for the presence while it lasts.
  const typing = $derived(chat.kind === 'dm' && typingStore.inChat(chat.id));
  /** The «/» menu of the composer: the commands a bot on the other side of a direct chat lists in its profile. */
  const botCommands = $derived(chat.kind === 'dm' && chat.peer_pubkey ? nameStore.profile(chat.peer_pubkey)?.commands ?? [] : []);

  // Leaving a chat drops reply/edit state, and a picture it had open.
  let lastChat = '';
  $effect(() => {
    if (chat.id !== lastChat) { lastChat = chat.id; replyTo = null; editing = null; error = ''; atBottom = true; untrack(() => letGo(picked, [])); picked = []; quality.reset(); earlierEmpty = 0; earlierFailed = false; earlierErrorText = ''; historyEnd = false; historyAsked = false; anchor = null; viewer.close(); stopChoosing(); forward.open = false; untrack(() => closeSearch(false)); }
  });

  // What another app shared into this chat (share/shareStore): its files are
  // attached once the composer may take files; its text is the draft already.
  $effect(() => {
    if (!shareStore.waitsFor(chat.id) || !canAttachNow) return;
    const share = shareStore.takeFor(chat.id);
    if (share) untrack(() => void receiveShare(share));
  });
  async function receiveShare(share: IncomingShare) {
    try {
      if (share.files.length) await attach(share.files.map((f) => f.path));
    } finally {
      // The copies the shell made are imported (or refused) by now: they go.
      void messengerApi.shares.forget(share.id);
    }
    if (share.refused.length) error = [error, $t('msg_sharein_refused', { names: share.refused.join(', ') })].filter(Boolean).join('\n');
  }

  /**
   * The mode of choosing messages: a tap ticks a message or an album
   * (Shift ticks the run from the last one), the header acts on what is
   * ticked. Only what may be forwarded is ticked (`forwardable`), at most
   * `MAX_FORWARD_MESSAGES` messages. The system «Назад» and Esc leave the
   * mode before they leave the chat.
   */
  let choosing = $state(false);
  let chosen = $state<string[]>([]);
  /** The row ticked last: where a Shift+click runs from. */
  let tickedLast: string | null = null;
  const units = $derived(choosing ? selectUnits(buildTimeline(chatStore.messages, { many: isGroup })) : []);
  const chosenSet = $derived(new Set(chosen));
  const atLimit = $derived(chosen.length >= MAX_FORWARD_MESSAGES);
  const chosenWords = $derived(choosing ? chosenText(chatStore.messages, chosen) : '');

  function startChoosing(ids: string[] = []) {
    menu.open = false;
    choosing = true;
    chosen = ids.slice(0, MAX_FORWARD_MESSAGES);
    tickedLast = ids.length ? units.find((u) => u.ids.includes(ids[0]))?.key ?? null : null;
  }

  function stopChoosing() {
    choosing = false;
    chosen = [];
    tickedLast = null;
  }

  $effect(() => {
    if (!choosing) return;
    return untrack(() => holdBack(stopChoosing, 'chooseMessages'));
  });

  // What was removed or failed meanwhile is ticked no more.
  $effect(() => {
    if (!choosing) return;
    const fit = new Set(units.flatMap((u) => u.ids));
    if (untrack(() => chosen).some((id) => !fit.has(id))) chosen = untrack(() => chosen).filter((id) => fit.has(id));
  });

  function tickUnit(u: Unit | undefined, range: boolean) {
    if (!u) return;
    const r = range && tickedLast ? addUnits(chosen, unitRange(units, tickedLast, u.key)) : toggleUnit(chosen, u);
    chosen = r.chosen;
    tickedLast = u.key;
    if (r.refused) toast.info($t('msg_fwd_limit', { n: String(MAX_FORWARD_MESSAGES) }));
  }

  function copyChosen() {
    if (!chosenWords) return;
    navigator.clipboard.writeText(chosenWords).then(() => toast.success($t('msg_text_copied'))).catch(() => {});
    stopChoosing();
  }

  async function deleteChosen() {
    const ids = [...chosen];
    if (!ids.length || !(await confirmStore.ask($t('msg_fwd_delete_confirm', { n: String(ids.length) }), $t('common_delete'), true, 'trash-2'))) return;
    stopChoosing();
    await guard(() => chatStore.removeMany(ids));
  }

  /** The sheet of a forward and what it forwards. */
  let forward = $state<{ open: boolean; ids: string[] }>({ open: false, ids: [] });
  function openForward(ids: string[]) {
    menu.open = false;
    if (ids.length) forward = { open: true, ids: [...ids] };
  }
  /** The message whose words are open to be selected (content/SelectTextDialog.svelte). */
  let selecting = $state<MessengerMessage | null>(null);
  /** The head, left sharp over the blur of that window. */
  let headEl = $state<HTMLElement | null>(null);
  function openSelect(m: MessengerMessage) {
    menu.open = false;
    selecting = m;
  }
  const copyText = (m: MessengerMessage) => navigator.clipboard.writeText(m.text ?? '').then(() => toast.success($t('msg_text_copied'))).catch(() => {});

  /** What of a pressed message (or its album) may be forwarded. */
  const fitOf = (m: MessengerMessage, album?: MessengerMessage[] | null) => (album?.length ? album : [m]).filter(forwardable).map((x) => x.id);

  // Esc leaves the mode first; a dialog, a menu or the viewer over the chat takes its own Esc.
  $effect(() => {
    const onkey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || !choosing || e.defaultPrevented || forward.open || menu.open || viewer.item) return;
      if (document.querySelector('[aria-modal="true"]')) return;
      e.preventDefault();
      stopChoosing();
    };
    window.addEventListener('keydown', onkey, true);
    return () => window.removeEventListener('keydown', onkey, true);
  });

  /**
   * The search of the conversation (the magnifier of the head): a field
   * under the head; while it asks something the conversation shows only
   * the messages the search found, as the chat draws them, the words
   * marked, the newest at the bottom, and no composer. A press on one
   * leaves the search and brings it into view; ×, Esc, the system «Назад»
   * and another chat leave it, and the view goes back where it was.
   */
  let searching = $state(false);
  /** The field. */
  let searchText = $state('');
  /** What is asked: the field after a pause in the typing. */
  let asked = $state('');
  /** What the search found for `asked`, the newest first, as pages of it came; `next`: where the page after them starts. */
  let found = $state<{ messages: MessengerMessage[]; total: number; next: SearchCursor | null; partial: boolean } | null>(null);
  let searchBusy = $state(false);
  /** A message pressed is being read into the conversation. */
  let reaching = $state(false);
  /** Raised by every question: the answer to an older one is dropped. */
  let searchGen = 0;
  /** The messages of the chat the last answer was asked over: when they change, the search is asked again. */
  let searchSeen: MessengerMessage[] | null = null;
  /** Where the conversation was when the search opened: by the message in view, not the pixel (pages read to reach a message lengthen it). */
  let searchFrom: ViewMark | null = null;
  let searchField = $state<HTMLInputElement | null>(null);
  const filtering = $derived(searching && !!asked);
  /** The conversation drawn in order of time. */
  const foundShown = $derived(found ? [...found.messages].reverse() : []);
  const SEARCH_DELAY_MS = 250;
  // The field takes 64 characters: four bytes each at most, within the 256 bytes the runtime takes (search_invalid).
  const SEARCH_PAGE = 50;
  /** Pages of the chat read to bring a found message into view (50 each); one further is not looked for. */
  const REACH_PAGES = 40;
  /** The most the runtime gives in one page (SEARCH_LIMIT_MAX). */
  const SEARCH_PAGE_MAX = 200;

  /** The message at the top of the view and how far below the view's top it stands; `atBottom`: the view was at the end. */
  type ViewMark = { id: string | null; offset: number; top: number; atBottom: boolean };

  function viewMark(): ViewMark | null {
    if (!scroller) return null;
    const top = scroller.getBoundingClientRect().top;
    for (const el of scroller.querySelectorAll<HTMLElement>('[data-mid]')) {
      const r = el.getBoundingClientRect();
      if (r.bottom > top) return { id: el.dataset.mid ?? null, offset: r.top - top, top: scroller.scrollTop, atBottom };
    }
    return { id: null, offset: 0, top: scroller.scrollTop, atBottom };
  }

  /** The view put back on `mark`: its message where it stood; the pixel only when that message is not drawn. */
  function toMark(mark: ViewMark) {
    if (!scroller) return;
    if (mark.atBottom) { scrollToBottom(); return; }
    const el = mark.id ? scroller.querySelector<HTMLElement>(`[data-mid="${mark.id}"]`) : null;
    if (el) scroller.scrollTop += el.getBoundingClientRect().top - scroller.getBoundingClientRect().top - mark.offset;
    else scroller.scrollTop = mark.top;
    seenHeight = scroller.scrollHeight;
  }

  /** `a` is older than `b` or the same: the order of the search's pages (time, then id). */
  function notNewer(a: SearchCursor, b: SearchCursor) {
    return a.created_at < b.created_at || (a.created_at === b.created_at && a.id <= b.id);
  }

  function openSearch(query = '') {
    menu.open = false;
    stopChoosing();
    if (!searching) {
      searchFrom = viewMark();
      searching = true;
    }
    if (query) { searchText = query; asked = query.trim(); }
    tick().then(() => searchField?.focus());
  }

  /** `restore`: the view goes back where it was before the search. */
  function closeSearch(restore = true) {
    if (!searching) return;
    searching = false;
    searchText = '';
    asked = '';
    found = null;
    searchBusy = false;
    searchPending = false;
    searchGen++;
    const from = searchFrom;
    searchFrom = null;
    if (!restore || !from) return;
    atBottom = from.atBottom;
    tick().then(() => toMark(from));
  }

  $effect(() => {
    if (!searching) return;
    return untrack(() => holdBack(() => closeSearch(), 'searchMessages'));
  });

  // The field is asked after a pause; emptied, it is let go at once.
  $effect(() => {
    if (!searching) return;
    const q = searchText.trim();
    const timer = setTimeout(() => (asked = q), q ? SEARCH_DELAY_MS : 0);
    return () => clearTimeout(timer);
  });

  $effect(() => {
    const q = asked;
    const id = chat.id;
    if (!q) { untrack(() => { found = null; searchGen++; searchBusy = false; searchPending = false; }); return; }
    untrack(() => runSearch(id, q));
  });

  /**
   * The first page for `q`. `upTo`: asked again under the same question, it reads pages down to that
   * match, the oldest shown, so nothing read is lost, and the message in view stays where it is.
   */
  async function runSearch(id: string, q: string, upTo: SearchCursor | null = null) {
    const gen = ++searchGen;
    searchBusy = true;
    searchSeen = chatStore.messages;
    try {
      let page = await messengerApi.search.messages(id, q, undefined, upTo ? SEARCH_PAGE_MAX : SEARCH_PAGE);
      if (gen !== searchGen) return;
      const messages = [...page.messages];
      while (upTo && page.next_before && !notNewer(page.next_before, upTo)) {
        const before = page.next_before;
        page = await messengerApi.search.messages(id, q, before, SEARCH_PAGE_MAX);
        if (gen !== searchGen) return;
        const known = new Set(messages.map((m) => m.id));
        messages.push(...page.messages.filter((m) => !known.has(m.id)));
      }
      if (gen !== searchGen) return;
      const mark = upTo ? viewMark() : null;
      found = { messages, total: page.total, next: page.next_before ?? null, partial: page.partial };
      if (mark) tick().then(() => toMark(mark));
      else { atBottom = true; tick().then(scrollToBottom); }
    } catch (e) {
      if (gen !== searchGen) return;
      found = { messages: [], total: 0, next: null, partial: false };
      error = explain(e);
    } finally {
      if (gen === searchGen) searchDone();
    }
  }

  /** A search asked again while another was under way: asked once that one is over, for it may have read too early. */
  let searchPending = false;

  /** The search asked again for as much as is shown, now or, while one is under way, after it. */
  function searchAgain(id: string) {
    if (searchBusy) { searchPending = true; return; }
    searchPending = false;
    const oldest = found?.messages.at(-1);
    if (chat.id === id && filtering && found) runSearch(id, asked, oldest ? { created_at: oldest.created_at, id: oldest.id } : null);
  }

  function searchDone() {
    searchBusy = false;
    if (searchPending) searchAgain(chat.id);
  }

  /** The page of what was found before the oldest shown: the scroll reached the top. */
  async function searchOlder() {
    const f = found;
    if (!f?.next || searchBusy) return;
    const gen = searchGen;
    const id = chat.id;
    searchBusy = true;
    holdView();
    try {
      const page = await messengerApi.search.messages(id, asked, f.next, SEARCH_PAGE);
      if (gen !== searchGen) return;
      const known = new Set(f.messages.map((m) => m.id));
      found = { messages: [...f.messages, ...page.messages.filter((m) => !known.has(m.id))], total: page.total, next: page.next_before ?? null, partial: page.partial };
      await tick();
      keepView();
    } catch (e) {
      if (gen === searchGen) error = explain(e);
    } finally {
      anchor = null;
      if (gen === searchGen) searchDone();
    }
  }

  // What the chat shows changed under the search (a message came, was edited, removed or let through): it is
  // asked again for as much as is shown. While the index is still being written, it is asked again after a while too.
  $effect(() => {
    const list = chatStore.messages;
    const partial = !!found?.partial;
    if (!filtering || reaching || (list === searchSeen && !partial)) return;
    const id = chat.id;
    const q = untrack(() => asked);
    const timer = setTimeout(() => untrack(() => {
      const oldest = found?.messages.at(-1);
      if (asked === q && found && !searchBusy) runSearch(id, q, oldest ? { created_at: oldest.created_at, id: oldest.id } : null);
    }), partial && list === searchSeen ? 3000 : 1000);
    return () => clearTimeout(timer);
  });

  /** A found message pressed: the search is left and the conversation shows it, unless it is too far up to read. */
  async function goToFound(messageId: string) {
    if (reaching) return;
    const id = chat.id;
    reaching = true;
    try {
      const shown = await chatStore.reach(messageId, REACH_PAGES).catch(() => false);
      if (chat.id !== id || chatStore.activeId !== id) return;
      if (!shown) { toast.info($t('msg_search_far')); return; }
      closeSearch(false);
      atBottom = false;
      await tick();
      jumpTo(messageId, false);
    } finally {
      reaching = false;
    }
  }

  /** A tap on a found message goes to it; one on what it holds (a link, a picture, a button) stays that one's. */
  function pressFound(e: MouseEvent, messageId: string) {
    const at = e.target as Element | null;
    if (at?.closest('a, button, input, audio, video, [role="button"]:not(.found-row)')) return;
    if (window.getSelection()?.toString()) return;
    void goToFound(messageId);
  }

  $effect(() => {
    const onkey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || !searching || choosing || e.defaultPrevented || forward.open || menu.open || viewer.item) return;
      if (document.querySelector('[aria-modal="true"]')) return;
      e.preventDefault();
      closeSearch();
    };
    window.addEventListener('keydown', onkey, true);
    return () => window.removeEventListener('keydown', onkey, true);
  });

  // A match of the search across the chats was pressed: the chat opens filtered by it.
  $effect(() => {
    const want = chatStore.openSearch;
    if (!want || want.chatId !== chat.id) return;
    chatStore.openSearch = null;
    untrack(() => openSearch(want.query));
  });

  // The list of transfers asked for a message of this chat: shown once the
  // chat has it, older pages read until it does.
  $effect(() => {
    const want = chatStore.jumpTo;
    if (!want || want.chatId !== chat.id || chatStore.loading || chatStore.activeId !== chat.id) return;
    chatStore.jumpTo = null;
    untrack(() => closeSearch(false));
    untrack(() => chatStore.reach(want.messageId))
      .then((shown) => {
        if (!shown || chatStore.activeId !== want.chatId) return;
        atBottom = false;
        tick().then(() => jumpTo(want.messageId, false));
      })
      .catch(() => {});
  });

  // New message at the tail: follow it when the user is already at the bottom.
  $effect(() => {
    void chatStore.tailTick;
    if (atBottom) tick().then(scrollToBottom);
  });

  // What is shown grows after it is drawn (a card, a picture), or the view shrinks as the keyboard
  // rises (on iOS over a quarter second): the latest message stays in view.
  $effect(() => {
    if (!content || !scroller) return;
    const watch = new ResizeObserver(() => { if (anchor) keepView(); else if (atBottom) scrollToBottom(); });
    watch.observe(content);
    watch.observe(scroller);
    return () => watch.disconnect();
  });

  // On the phone the composer is glass over the conversation: the messages
  // end above it and pass under it when scrolled.
  let bottomH = $state(0);
  $effect(() => { void bottomH; if (atBottom) tick().then(scrollToBottom); });

  // The keyboard takes height away: keep the latest message in view.
  $effect(() => onKeyboard(() => { if (atBottom) tick().then(scrollToBottom); }));

  /** Height of what is shown when it was last looked at. */
  let seenHeight = 0;

  function scrollToBottom() {
    if (!scroller) return;
    seenHeight = scroller.scrollHeight;
    scroller.scrollTop = scroller.scrollHeight;
  }

  async function onscroll() {
    if (!scroller) return;
    if (anchor) {
      // A page of the past is on its way: the content grows above, the
      // message in view stays; a scroll of the reader moves what is held.
      if (scroller.scrollHeight !== anchor.height) keepView();
      else anchor.fromBottom = scroller.scrollHeight - scroller.scrollTop;
      return;
    }
    // What the search found: its next page, not the chat's.
    if (filtering) {
      seenHeight = scroller.scrollHeight;
      atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
      if (scroller.scrollTop < 120) void searchOlder();
      return;
    }
    // Up, by the reader: the view put at the end of a chat a little
    // longer than the screen asks the relays nothing.
    const up = scroller.scrollTop < lastTop;
    lastTop = scroller.scrollTop;
    // The distance grew because the content did, not because the user left.
    if (atBottom && scroller.scrollHeight !== seenHeight) { scrollToBottom(); return; }
    seenHeight = scroller.scrollHeight;
    atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
    if (scroller.scrollTop < 120 && chatStore.hasMore && !chatStore.loadingOlder) {
      const before = scroller.scrollHeight;
      await chatStore.loadOlder();
      await tick();
      // Keep the viewport on the same message after older ones are prepended.
      if (scroller) scroller.scrollTop += scroller.scrollHeight - before;
    } else if (up && scroller.scrollTop < 120) pullEarlier();
  }
  let lastTop = 0;

  /**
   * Neither a group nor a direct chat reads its whole past at the start
   * (a device that signed in again holds only the newest window of its
   * inbox): when the pages on the device are over, older messages are
   * asked of the relays — by the button, by scrolling to the top, or by
   * pulling past it (the wheel, a finger) when everything fits on one
   * screen. A group stops after two asks in a row the relays answered
   * with nothing (`windowsEmpty`); an ask no relay took is no miss: the
   * button stays, and scrolling asks again only once the link is back. A
   * direct chat stops when its server says it has nothing older (`end`). An
   * empty direct chat (an old contact on a new device) asks once by
   * itself.
   */
  let earlierEmpty = $state(0);
  let earlierBusy = $state(false);
  /** The last ask failed: scrolling to the top does not ask again until the link comes back or the button is pressed. */
  let earlierFailed = false;
  /** The text of the line that the failed ask for earlier messages put up: only that line goes when the link is back. */
  let earlierErrorText = '';
  let historyEnd = $state(false);
  /** This direct chat asked its server already, here: an ask that found nothing yet leaves the button to ask on. */
  let historyAsked = $state(false);
  const isDirect = $derived(chat.kind === 'dm' && chat.id.startsWith('dm:'));
  const canLoadEarlier = $derived(
    !chatStore.hasMore && !chatStore.loading && chatStore.activeId === chat.id && (
      isGroup ? moreHistory && chatStore.messages.length > 0 && earlierEmpty < GROUP_EMPTY_END : isDirect && sessionActive && !historyEnd
    ),
  );
  /** A group offers its button; a direct chat asks by itself at the top, and offers it after an ask that found nothing yet. */
  const showEarlier = $derived(canLoadEarlier && (isGroup || historyAsked));

  /**
   * What stays in view while a page is put above: the distance of the
   * view from the end of the content (`fromBottom`) at the content's
   * height `height`. The watcher of the content keeps it as the page and
   * the messages the relays bring come in.
   */
  let anchor: { fromBottom: number; height: number } | null = null;

  function holdView() {
    if (scroller) anchor = { fromBottom: scroller.scrollHeight - scroller.scrollTop, height: scroller.scrollHeight };
  }

  function keepView() {
    if (!anchor || !scroller || scroller.scrollHeight === anchor.height) return;
    scroller.scrollTop = scroller.scrollHeight - anchor.fromBottom;
    anchor.height = scroller.scrollHeight;
    seenHeight = scroller.scrollHeight;
  }

  function pullEarlier() {
    if (canLoadEarlier && !earlierBusy && !searching && !earlierFailed) loadEarlier();
  }

  // The link back: scrolling to the top asks again.
  $effect(() => {
    if (linked) {
      earlierFailed = false;
      // The line that the failed ask for earlier messages left goes with the cause; an error of another kind stays.
      const next = withoutEarlierError(untrack(() => error), earlierErrorText);
      if (next !== untrack(() => error)) error = next;
      earlierErrorText = '';
    }
  });

  /** What a failed ask of the relays says: no relay took it — no connection, try again later. */
  function askFailed(e: unknown): string {
    return e === OFFLINE || relaysUnreached(messengerError(e)) ? $t('msg_search_ask_offline') : explain(e);
  }

  async function loadEarlier() {
    const first = chatStore.messages[0];
    if (earlierBusy || (isGroup && !first)) return;
    const id = chat.id;
    error = ''; earlierBusy = true;
    const wasAtBottom = atBottom;
    // The view is not at the bottom while the past comes, or a history
    // that fit the screen would be pulled down to its end by the watcher
    // of the content; and the message in view stays where it is.
    atBottom = false;
    holdView();
    let added = 0;
    try {
      // Before the oldest message shown; an empty chat, before now.
      const before = first?.created_at ?? Math.floor(Date.now() / 1000);
      let got: number;
      if (isGroup) {
        // Without the relays a window comes back empty, as if they had nothing older: it is not asked.
        if (!linked) throw OFFLINE;
        got = await messengerApi.groups.history(id.slice(6), before, 200);
      } else {
        if (chat.id === id) historyAsked = true;
        const page = await messengerApi.chats.history(id, before);
        if (chat.id === id) historyEnd = page.end;
        got = page.older;
      }
      if (chat.id !== id) return;
      added = await chatStore.loadOlder(true);
      await tick();
      keepView();
      if (isGroup) earlierEmpty = windowsEmpty(earlierEmpty, got, linked, added);
      earlierFailed = false;
    } catch (e) {
      if (chat.id !== id) return;
      // No miss: the button stays for when the link is back.
      error = askFailed(e);
      earlierErrorText = error;
      earlierFailed = true;
    } finally {
      earlierBusy = false;
      anchor = null;
      if (chat.id === id && scroller) {
        seenHeight = scroller.scrollHeight;
        // Still all on one screen: there is nothing to scroll to.
        const fits = scroller.scrollHeight <= scroller.clientHeight;
        atBottom = added === 0 || fits ? wasAtBottom : scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
      }
    }
  }

  /**
   * «Запросить с сервера» under «Ничего не найдено» (askServer.ts): older
   * messages of the chat come the way «Загрузить раньше» brings them — a
   * direct chat's `dm_history` before the oldest message the device holds
   * (one ask per server at a time in the runtime: another chat waits for it
   * and finds what it brought), a group's window of 1000 events — and the
   * search is asked again. Cancelled, an ask begun runs out in the runtime,
   * its messages stay, and nothing more is begun; the next press waits for
   * the last one to be over. While the archive brings
   * this chat's months back, it is waited for instead.
   */
  /** Messages of the chat read at once to find the oldest one held (the most the runtime gives). */
  const HELD_PAGE = 500;
  /** A group's window of events per ask (`HISTORY_WINDOW_MAX`). */
  const GROUP_WINDOW = 1000;
  /** A press under way: what it asked, and whether it was cancelled. */
  type Ask = { chatId: string; query: string; cancelled: boolean };
  let asking = $state.raw<Ask | null>(null);
  /** How many older messages of the chat the press brought so far. */
  let askLoaded = $state(0);
  /** The last press, run out even when it was cancelled (an ask begun is not taken back): the next waits for it. */
  let pressRunning: Promise<void> | null = null;
  /** The oldest message of this chat on the device, as far as the last look read (`null`: none). */
  let held: { chatId: string; floor: number | null } | null = null;
  const restoringHere = $derived(archiveStore.isRestoring(scopeOfChat(chat.id)));
  /** The relays of the chat have nothing older: the same word «Загрузить раньше» has. */
  const serverEnd = $derived(isGroup ? earlierEmpty >= GROUP_EMPTY_END : historyEnd);
  const canAsk = $derived(!serverEnd && (isGroup ? moreHistory : isDirect && sessionActive));

  /**
   * The messages of `id` older than `from` (all, for null) on the device: how many, and the oldest one's time.
   * `live` false between pages: the reading stops, `done` false.
   */
  async function readDown(id: string, from: number | null, live: () => boolean): Promise<{ count: number; floor: number | null; done: boolean }> {
    let floor = from;
    let count = 0;
    for (;;) {
      const page = await messengerApi.chats.messages(id, floor ?? undefined, HELD_PAGE);
      if (page.length) floor = Math.min(...page.map((m) => m.created_at));
      count += page.length;
      if (page.length < HELD_PAGE) return { count, floor, done: true };
      if (!live()) return { count, floor, done: false };
    }
  }

  /** The oldest message of `id` on the device: the window's first when the window holds them all, else read down past it once. */
  async function heldFloor(id: string, live: () => boolean): Promise<number | null> {
    if (held?.chatId === id) return held.floor;
    const first = chatStore.activeId === id ? chatStore.messages[0] : undefined;
    if (first && !chatStore.hasMore) return (held = { chatId: id, floor: first.created_at }).floor;
    const down = await readDown(id, first?.created_at ?? null, live);
    // Cut short by a cancel, it is not the oldest: the next press reads again.
    if (down.done) held = { chatId: id, floor: down.floor };
    return down.floor;
  }

  /** The relays are not reached: the press stops and the button stays, nothing is said of the end. */
  const OFFLINE = new Error('no relay connected');

  /** One ask of the relays; what it says of the end is the chat's, as «Загрузить раньше» keeps it. */
  async function askRelays(id: string, before: number): Promise<{ end: boolean }> {
    // Without the relays a group's window comes back empty, as if they had nothing older: it is not asked.
    if (!linked) throw OFFLINE;
    const ask = isGroup ? messengerApi.groups.history(id.slice(6), before, GROUP_WINDOW) : messengerApi.chats.history(id, before);
    const got = await ask;
    if (chat.id !== id) return { end: false };
    if (typeof got === 'number') {
      // The link lost meanwhile: an empty window says nothing of the end.
      if (got === 0 && !linked) throw OFFLINE;
      // A group: two windows in a row that bring nothing are its end.
      earlierEmpty = windowsEmpty(earlierEmpty, got, true);
      return { end: earlierEmpty >= GROUP_EMPTY_END };
    }
    historyAsked = true;
    if (got.end) historyEnd = true;
    return { end: got.end };
  }

  function cancelAsk() {
    if (asking) asking.cancelled = true;
    asking = null;
  }

  async function askServer() {
    if (asking || !canAsk || !asked) return;
    const run: Ask = { chatId: chat.id, query: asked, cancelled: false };
    asking = run;
    askLoaded = 0;
    error = '';
    const last = pressRunning;
    const press = (async () => {
      // The press before, cancelled, may still be reading or asking: one press at a time asks the relays.
      if (last) await last;
      await runPress(run);
    })();
    pressRunning = press;
    await press;
    if (pressRunning === press) pressRunning = null;
  }

  async function runPress(run: Ask) {
    const id = run.chatId;
    const live = () => !run.cancelled && searching && chat.id === id && asked === run.query;
    try {
      await askRounds({
        floor: () => heldFloor(id, live),
        ask: (before) => askRelays(id, before),
        under: async (floor) => {
          // Read to the end even when cancelled: the floor kept must be the oldest.
          const down = await readDown(id, floor, () => true);
          if (held?.chatId === id) held = { chatId: id, floor: down.floor };
          // The window learns there is more above it, as after «Загрузить раньше».
          if (down.count > 0 && chatStore.activeId === id) chatStore.hasMore = true;
          return down;
        },
        search: async () => {
          const oldest = found?.messages.at(-1);
          await runSearch(id, run.query, oldest ? { created_at: oldest.created_at, id: oldest.id } : null);
          return found?.total ?? 0;
        },
        live,
        loaded: (n) => (askLoaded = n),
        now: () => Math.floor(Date.now() / 1000),
      }, found?.total ?? 0);
    } catch (e) {
      if (live()) error = askFailed(e);
    } finally {
      if (asking === run) asking = null;
    }
  }

  // Another question, another chat or no search: a press under way stops asking.
  $effect(() => {
    const q = asked;
    const id = chat.id;
    const on = searching;
    untrack(() => { if (asking && (!on || asking.query !== q || asking.chatId !== id)) cancelAsk(); });
  });
  // The window closed (the list, a chat of another kind): its press begins nothing more.
  $effect(() => () => { if (asking) asking.cancelled = true; });

  // The archive brings this chat's months back: the search is asked again as they come, at most once a second, and once more when they are all here.
  let archiveTimer: ReturnType<typeof setTimeout> | null = null;
  let wasRestoring = false;
  $effect(() => {
    void archiveStore.progress;
    const on = restoringHere;
    const ended = wasRestoring && !on;
    wasRestoring = on;
    if (!filtering || (!on && !ended) || archiveTimer) return;
    const id = chat.id;
    archiveTimer = setTimeout(() => untrack(() => {
      archiveTimer = null;
      held = null;
      searchAgain(id);
    }), 1000);
  });
  $effect(() => () => { if (archiveTimer) clearTimeout(archiveTimer); });

  // An empty chat with a contact asks its server once by itself: a contact
  // of long ago on a device that signed in again has nothing here yet. A
  // chat just opened with somebody new asks only when pulled: the first
  // ask of a server reads from the top and costs pages.
  let askedEmpty = '';
  $effect(() => {
    if (!canLoadEarlier || isGroup || !chat.is_contact || chatStore.messages.length > 0 || askedEmpty === chat.id) return;
    askedEmpty = chat.id;
    untrack(() => loadEarlier());
  });

  /** Pulling past the top: the wheel up, or a finger down, with nothing above to scroll to. */
  let touchFrom: number | null = null;
  const PULL_PX = 56;
  function onwheel(e: WheelEvent) {
    if (e.deltaY < 0 && scroller && scroller.scrollTop <= 0) pullEarlier();
  }
  function ontouchstart(e: TouchEvent) {
    touchFrom = scroller && scroller.scrollTop <= 0 ? e.touches[0]?.clientY ?? null : null;
  }
  function ontouchmove(e: TouchEvent) {
    if (touchFrom === null || !scroller || scroller.scrollTop > 0) return;
    if ((e.touches[0]?.clientY ?? touchFrom) - touchFrom > PULL_PX) {
      touchFrom = null;
      pullEarlier();
    }
  }
  // Listened to without holding the scroll back (passive): the pull only watches.
  $effect(() => {
    const el = scroller;
    if (!el) return;
    const passive = { passive: true } as const;
    el.addEventListener('wheel', onwheel, passive);
    el.addEventListener('touchstart', ontouchstart, passive);
    el.addEventListener('touchmove', ontouchmove, passive);
    return () => {
      el.removeEventListener('wheel', onwheel);
      el.removeEventListener('touchstart', ontouchstart);
      el.removeEventListener('touchmove', ontouchmove);
    };
  });

  /** Relationship refusals arrive as stable codes; everything else as text. */
  function explain(e: unknown): string {
    watch = watchRefused(watch, pqWaits(e));
    const own = explainError?.(e);
    if (own) return own;
    const code = dmErrorCode(e);
    if (code) return $t(`msg_err_${code}` as "msg_err_dm_blocked", { name: chat.title });
    return mediaErrorText(e, (key) => $t(key));
  }

  async function act(a: DmAction) {
    if (a === "block" && !(await confirmStore.ask($t("msg_rel_confirm_block", { name: chat.title }), $t("msg_rel_cta_block"), true, "user-cancel"))) return;
    if (a === "remove" && chat.is_contact && chat.mode === "full_chat" && !(await confirmStore.ask($t("msg_rel_confirm_remove", { name: chat.title }), $t("msg_rel_cta_remove"), true, "user-minus"))) return;
    acting = true;
    try { await chatStore.act(chat.id, a); }
    catch (e) { toast.error(explain(e), { action: false }); }
    finally { acting = false; }
  }

  function openChatMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    chatMenu = { open: true, x: r.right - (menuWidth ?? 200), y: r.bottom + 4 };
  }

  /** A red row of a menu (not a line, a title or a pair). */
  const isDanger = (e: MenuEntry) => (e.type === undefined || e.type === 'item') && !!e.danger;

  const chatItems = $derived.by((): MenuEntry[] => {
    // The search is the head's magnifier on a phone as on a computer (the owner, 2026-11-27), not a row of ⋮.
    const list: MenuEntry[] = [];
    list.push(...(leadEntries ?? []));
    // A chat of two: the relation first, what may be undone in the middle, the dangerous ones red and last
    // (the groups of the menu by a line, mockups c1.js); a group's own red entries go last too, as a channel's ⋮.
    const danger: MenuEntry[] = [];
    if (chatEntries) for (const e of chatEntries) (isDanger(e) ? danger : list).push(e);
    else {
      // The home chat with a person: a private chat on a server of mine is offered here.
      if (chat.kind === "dm" && chat.peer_pubkey && !chat.server_id && !chat.bot && chat.mode !== "blocked" && serverStore.list?.length) {
        const peer = chat.peer_pubkey;
        list.push({ label: $t("msg_srv_invite_title"), icon: "server-2", onselect: () => privateInvite.show({ peer }) });
      }
      // A banned key cannot be unblocked, so the menu has no way back for it.
      if (chat.mode === "blocked") { if (!chat.banned) list.push({ label: $t("msg_rel_cta_unblock"), icon: "user-check", onselect: () => act("unblock") }); }
      else {
        if (chat.is_contact) list.push({ label: $t("msg_rel_cta_remove"), icon: "user-minus", onselect: () => act("remove") });
        // The bot of Veydan Cloud is approved by the build and is nobody's contact.
        else if (chat.mode !== "request_received" && !chat.bot) list.push({ label: $t("msg_rel_cta_add"), icon: "user-plus", onselect: () => act("request") });
        danger.push({ label: $t("msg_rel_cta_block"), icon: "user-cancel", danger: true, onselect: () => act("block") });
      }
    }
    // A person can be reported even after being blocked; the bot of Veydan Cloud is ours.
    if (chat.kind === "dm" && chat.peer_pubkey && !chat.bot) {
      const accused = chat.peer_pubkey;
      danger.push({ label: $t("msg_report"), icon: "alert-triangle", danger: true, onselect: () => reportStore.open({
        accused, name: chat.title, context: { t: chat.mode === "request_received" ? "request" : "dm" }, canBlock: chat.mode !== "blocked",
      }) });
    }
    // No line on top of the menu or twice in a row (the bot of Veydan Cloud has no entries of a relation).
    if (list.length && list[list.length - 1].type !== "separator") list.push({ type: "separator" });
    // A failure is the toast of the list of chats, with «Повторить».
    const id = chat.id;
    const pinned = chat.pinned, muted = chat.is_muted;
    list.push({ label: pinned ? $t("msg_chat_unpin") : $t("msg_chat_pin"), icon: "pin", onselect: () => chatAct(pinned ? "msg_chat_unpin_failed" : "msg_chat_pin_failed", () => chatStore.setPinned(id, !pinned)) });
    list.push({ label: muted ? $t("msg_chat_unmute") : $t("msg_chat_mute"), icon: muted ? "bell" : "bell-off", onselect: () => chatAct(muted ? "msg_chat_unmute_failed" : "msg_chat_mute_failed", () => chatStore.setMuted(id, !muted)) });
    // An archived chat is closed (as a deleted one): its page is left with it.
    const archive = !chat.archived;
    list.push({ label: chat.archived ? $t("msg_chat_unarchive") : $t("msg_chat_archive"), icon: "archive", onselect: () => chatAct(archive ? "msg_chat_archive_failed" : "msg_chat_unarchive_failed", async () => {
      await chatStore.setArchived(id, archive);
      if (!archive) return;
      toast.undo($t('msg_chat_archived_toast'), { icon: 'archive', onAction: () => chatAct('msg_chat_unarchive_failed', () => chatStore.setArchived(id, false)) });
      onback?.();
    }) });
    // A group is left, not deleted: its own entries say how.
    if (!isGroup) danger.push({ label: $t("msg_chat_delete"), icon: "trash-2", danger: true, onselect: async () => { if (await confirmStore.ask($t("msg_chat_delete_confirm", { name: chat.title }), $t("common_delete"), true, "trash-2", $t("msg_chat_delete_title"))) { await chatStore.deleteChat(chat.id); onback?.(); } } });
    if (danger.length) list.push({ type: "separator" }, ...danger);
    return list;
  });

  async function guard(fn: () => Promise<unknown>) {
    error = '';
    watch = { ...watch, came: false };
    refusedText = false;
    try { await fn(); } catch (e) { error = explain(e); }
  }

  async function send(text: string, fmt: TextFormat | null) {
    error = '';
    watch = { ...watch, came: false };
    refusedText = true;
    try {
      if (editing) {
        // A refused edit stays an edit: the mode and the text wait for the second try, which is never a new message.
        const id = editing.id;
        await editKeeping(() => editing, () => (editing = null), id, () => chatStore.edit(id, text, fmt));
      } else if (picked.length) {
        await sendPicked(text, fmt);
      } else {
        const quoted = replyTo;
        atBottom = true;
        // A refused answer is still an answer: the quote comes back with the text.
        await replyKeeping(quoted, () => replyTo, () => editing, (m) => (replyTo = m), () => chatStore.send(text, quoted?.id, fmt));
      }
    } catch (e) {
      error = explain(e);
      throw e;
    }
  }

  async function record(rec: MessengerRecording) {
    error = "";
    refusedText = false;
    atBottom = true;
    try { await chatStore.sendRecording(rec); }
    catch (e) { error = explain(e); throw e; }
  }

  /** My last message that ↑ in an empty field edits. */
  const lastEditable = () => lastOfMine(chatStore.messages, chat.can_send);
  function editLast() {
    const mine = lastEditable();
    if (mine) { replyTo = null; editing = mine; }
  }

  /**
   * Picked files wait above the field until they are sent; `file` is `null` while it is read in.
   * A video carries a frame of it (`poster`): the tray shows it, and so does the other side before the file is there.
   * `asFile`: the sheet's «Файл» gave it, and it goes as it is whatever level the others go at.
   */
  /** `framing`: a video whose frame the webview is still taking; it waits for it, as a file still loading does (sent before it, it went with no preview: the other side saw an empty block). */
  let picked = $state<{ key: number; file: MessengerPicked | null; poster?: MessengerPoster | null; asFile?: boolean; framing?: boolean }[]>([]);
  let pickSeq = 0;
  const attached = $derived(picked.length === 0 ? null : picked.some((p) => !p.file || p.framing) ? 'loading' : 'ready');
  /** The level the photos of this sending go at (the owner's per-send choice, 2026-12-19): SD at every new sending. */
  const quality = new QualityChoice();
  /**
   * The choice is shown while a photo it applies to is picked, or a video where this device compresses
   * videos (one «Файл» gave goes as it is). Videos alone where they go as they are: no choice.
   */
  const pictures = $derived(picked.some((p) => !p.asFile && ((p.file?.kind === 'image' && qualityApplies(p.file.name)) || (p.file?.kind === 'video' && videoPlans.transcoder))));
  /** A video the choice governs is picked: the choice is named for photos and videos. */
  const governedVideos = $derived(picked.some((p) => !p.asFile && p.file?.kind === 'video') && videoPlans.transcoder);

  /** What a picked video becomes at the level it goes at: its size, what it comes out as, or that it goes as it is here. */
  function videoLine(p: { file: MessengerPicked | null; asFile?: boolean }) {
    if (p.file?.kind !== 'video') return null;
    const level = levelOf(p, quality.value);
    const label = planLabel(videoPlans.of(p.file.path, level, p.file.size), level, p.file.size, (n) => bytes(n, localeTag($locale)));
    return { ...label, note: label.uncompressed ? $t('msg_video_not_compressed') : '' };
  }

  /**
   * What a picked photo becomes at the level it goes at: made smaller as soon as it is picked, its size and the
   * exact size of what is sent, the place of that line kept while it is made. `null` for one that goes as it is
   * (Full, «Файл», a GIF, one the runtime leaves): the tile says its size alone.
   */
  function photoLine(p: { file: MessengerPicked | null; asFile?: boolean }) {
    if (p.file?.kind !== 'image') return null;
    const level = photoAskedAt({ name: p.file.name, note: p.file.note, asFile: p.asFile }, quality.value);
    if (!level) return null;
    const label = photoLabel(photoPlans.of(p.file.path, level), p.file.size, (n) => bytes(n, localeTag($locale)));
    return label.to || label.pending ? { ...label, note: '' } : null;
  }

  /**
   * The picture a tile of the tray shows: what the import handed over (a small picture, the frame of a video), else
   * the preview the runtime reads as it makes the photo ready at the level it goes at. Never the file itself: an
   * album of camera photos drawn whole in tiles a finger wide stalled the app.
   */
  function pickShown(p: { file: MessengerPicked | null; asFile?: boolean }): string | null {
    if (!p.file) return null;
    if (p.file.preview) return p.file.preview;
    if (p.file.kind !== 'image' || p.file.note) return null;
    const level = levelOf(p, quality.value);
    const thumb = photoPlans.thumbOf(p.file.path, level);
    if (thumb) return thumb;
    // Read, and nothing decodes there (a format only the webview draws): the file, from its own address.
    return photoPlans.of(p.file.path, level) ? p.file.url ?? null : null;
  }

  /**
   * Picked files that left the tray unsent (taken out, replaced by their drawn version, the tray left with the chat):
   * the runtime stops making the photos among them it was making ahead, but one another tile still holds.
   */
  function letGo(gone: typeof picked, kept: typeof picked = picked) {
    const files = (list: typeof picked) => list.flatMap((x) => (x.file ? [{ ...x.file, asFile: x.asFile }] : []));
    for (const path of pathsToForget(files(gone), files(kept))) photoPlans.forget(path);
  }
  // A window closed with files in its tray: they were not sent.
  onDestroy(() => letGo(picked, []));

  /** The name of a picked path, for a note before the file is read: `content://…/IMG_1.jpg` too. */
  function pathName(path: string): string {
    const last = path.split(/[\\/]/).filter(Boolean).pop() ?? path;
    try { return decodeURIComponent(last); } catch { return last; }
  }

  /**
   * Picked paths: the picker, a drop, the clipboard of a computer, a phone's `content://`.
   * From the sheet: `quality` is the level chosen in its gallery, for this sending; `asFile` marks the files
   * of its «Файл», which go as they are (a photo among them is not made smaller) and leave the level of the others.
   */
  function attach(paths: string[], opts: AttachOptions = {}) {
    if (canAttachNow && !opts.asFile) quality.fromSheet(opts.quality);
    return attachEach(paths, pathName, (p) => messengerApi.media.importPicked(p, !!opts.asFile), !!opts.asFile);
  }

  /** Files the webview handed over on a paste, as bytes; one too large for that goes by its path when the computer's clipboard names it. */
  async function attachFiles(files: File[]) {
    if (files.some((f) => f.size > MAX_PASTE_BYTES)) return attachClipboard();
    return attachEach(files, (f) => f.name || 'image', (f) => messengerApi.media.importBytes(f, f.name || undefined));
  }

  /** What the clipboard holds when the webview handed over nothing: a computer's copied files or picture, a phone's picture. */
  async function attachClipboard() {
    if (!canAttachNow) return;
    try {
      // A computer's clipboard is read by the runtime; a phone's (the runtime answers nothing there) through the shell.
      let paths = await messengerApi.media.pasteClipboard();
      if (!paths.length) paths = [await clipboardPicture()].filter((u): u is string => !!u);
      if (paths.length) await attach(paths);
      else toast.info($t('msg_paste_empty'));
    } catch (e) {
      error = explain(e);
    }
  }

  // A paste with the focus nowhere in particular (Ctrl+V over the chat): as into the field. The field's own
  // paste takes what is to be attached first; another field, an editor or a dialog keeps its paste.
  $effect(() => {
    const onpaste = (e: ClipboardEvent) => {
      if (e.defaultPrevented || !canAttachNow) return;
      const at = document.activeElement as HTMLElement | null;
      if (at?.closest('input, textarea, [contenteditable=""], [contenteditable="true"], [role="dialog"]')) return;
      const take = classifyPaste(e.clipboardData);
      if (take.kind === 'files') { e.preventDefault(); void attachFiles(take.files); }
      else if (take.kind === 'native') { e.preventDefault(); void attachClipboard(); }
    };
    // The phone: pictures a keyboard inserted into the field (Gboard), as `content://` URIs from the shell.
    const received = (e: Event) => {
      const uris = (e as CustomEvent<unknown>).detail;
      if (Array.isArray(uris)) void attach(uris.filter((u): u is string => typeof u === 'string' && u.startsWith('content://')));
    };
    window.addEventListener('paste', onpaste);
    window.addEventListener(RECEIVED_CONTENT, received);
    return () => {
      window.removeEventListener('paste', onpaste);
      window.removeEventListener(RECEIVED_CONTENT, received);
    };
  });

  // Files dropped on the chat from the computer's file manager: Tauri gives their paths and lets them in as picked.
  // Only on the chat itself: a drop on a dialog over it (the avatar's) is that dialog's.
  // A computer with a mouse: a touch screen has nothing to drop.
  const canDrop = isTauriHost && !(typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches);
  let dropOver = $state(false);
  let windowEl = $state<HTMLElement | null>(null);
  let composer = $state<ReturnType<typeof Composer> | null>(null);
  function onChat(x: number, y: number): boolean {
    const s = navigator.userAgent.includes('Linux') ? 1 : window.devicePixelRatio || 1;
    const hit = document.elementFromPoint(x / s, y / s);
    return !!hit && !!windowEl?.contains(hit);
  }
  $effect(() => {
    if (!canDrop) return;
    let un: (() => void) | null = null;
    let disposed = false;
    void import('@tauri-apps/api/webview').then(({ getCurrentWebview }) =>
      getCurrentWebview().onDragDropEvent((event) => {
        const ev = event.payload;
        if (ev.type === 'leave') { dropOver = false; return; }
        if (ev.type === 'enter' || ev.type === 'over') { dropOver = untrack(() => canAttachNow) && onChat(ev.position.x, ev.position.y); return; }
        if (ev.type === 'drop') {
          const over = onChat(ev.position.x, ev.position.y);
          dropOver = false;
          if (over && ev.paths.length) void attach(ev.paths);
        }
      }),
    ).then((u) => { if (disposed) u(); else un = u; }).catch(() => {});
    return () => { disposed = true; un?.(); };
  });

  /** Attachments may be added now: as the attach button (no session, a mode without files, an edit). */
  const canAttachNow = $derived(sessionActive && canAttach && !editing);

  /** `asFile`: the files go as they are (the sheet's «Файл»); the mark stays with each of them in the tray. */
  async function attachEach<T>(items: T[], nameOf: (item: T) => string, load: (item: T) => Promise<MessengerPicked>, asFile = false) {
    if (!canAttachNow) return;
    error = "";
    const refused: string[] = [];
    const other: string[] = [];
    const asFiles: string[] = [];
    for (const p of items) {
      const key = ++pickSeq;
      picked = [...picked, { key, file: null, ...(asFile ? { asFile } : {}) }];
      try {
        const file = await load(p);
        // The runtime refuses a file over the limit; one that told no size then is caught here.
        if (file.size > MAX_SEND_BYTES) throw new Error(`err.file_too_large: ${file.name}`);
        // A video the webview reads waits for its frame: the sending is held until it is there or the webview gives none.
        const frameUrl = file.kind === 'video' ? file.url : null;
        picked = picked.map((x) => (x.key === key ? { ...x, file, ...(frameUrl ? { framing: true } : {}) } : x));
        // A photo the phone could not bring to a common format goes as a file; the user is told.
        if (file.note === 'unsupported_format') asFiles.push(`${file.name}: ${$t('msg_attach_as_file')}`);
        if (frameUrl) {
          const poster = await videoPoster(frameUrl);
          picked = picked.map((x) => {
            if (x.key !== key) return x;
            const { framing: _framing, ...rest } = x;
            return poster ? { ...rest, file: { ...file, preview: posterUrl(poster) }, poster } : rest;
          });
        }
      } catch (e) {
        picked = picked.filter((x) => x.key !== key);
        // A `content://` path names nothing a person reads: the refusal carries the file's name.
        if (mediaErrorCode(e) === 'err.file_too_large') refused.push($t('msg_xfer_too_big', { name: tooLargeName(e) ?? nameOf(p) }));
        else other.push(explain(e));
      }
    }
    // Nothing could be picked: the level the sheet chose goes with nothing.
    if (!picked.length) quality.reset();
    error = [...refused, ...asFiles, ...other].join('\n');
  }

  /** A picture of a message, drawn on: it goes into the tray as a pasted one does (the loading tile, the size check, the errors). */
  async function editViewed(item: ViewerItem) {
    let source;
    try { source = await messageSource(item.messageId, item.name); }
    catch (e) { toast.error(explain(e), { action: false }); return; }
    if (!source) { toast.error($t('imged_failed_open'), { action: false }); return; }
    const at = chat.id;
    const out = await editPicture(source);
    // The user left the editor: the viewer stays as it was. Another chat was opened meanwhile (a tapped notification): the picture is not its.
    if (!out || chat.id !== at) return;
    viewer.dismiss();
    await attachEach([out], (o) => o.name, (o) => messengerApi.media.importBytes(o.blob, o.name));
    composer?.focus();
  }

  /** A picture of the tray, drawn on: the result takes the place of that entry once it is imported; until then the old one stays. */
  async function editPicked(key: number) {
    const entry = picked.find((x) => x.key === key);
    const file = entry?.file;
    if (!file || file.kind !== 'image' || file.note || !editable(file.name, file.mime)) return;
    // The picture itself, asked for now: the tray holds only its preview.
    const whole = await messengerApi.media.importPicked(file.path, !!entry?.asFile, true).catch(() => null);
    if (!whole?.preview) { error = $t('imged_failed_open'); return; }
    const out = await editPicture({ src: whole.preview, name: file.name, mime: file.mime });
    if (!out) return;
    try {
      const next = await messengerApi.media.importBytes(out.blob, out.name);
      if (next.size > MAX_SEND_BYTES) throw new Error(`err.file_too_large: ${next.name}`);
      // Removed meanwhile: the result goes nowhere.
      const before = picked.filter((x) => x.key === key);
      picked = replaceByKey(picked, key, { file: next });
      // The drawn file stands in the place of the old one: the old is not sent.
      if (before.length) letGo(before);
      error = '';
    } catch (e) {
      error = mediaErrorCode(e) === 'err.file_too_large' ? $t('msg_xfer_too_big', { name: tooLargeName(e) ?? out.name }) : explain(e);
    }
  }

  function unpick(key: number) {
    const gone = picked.filter((x) => x.key === key);
    picked = picked.filter((x) => x.key !== key);
    letGo(gone);
    if (!picked.length) quality.reset();
  }

  /**
   * Picked together, sent together: one album, the text as its caption.
   * The caption goes with the last file, so the list of chats shows it.
   * With a reply the text goes on its own after the files, as the reply.
   */
  async function sendPicked(text: string, fmt: TextFormat | null) {
    const files = picked.flatMap((x) => (x.file ? [{ ...x.file, poster: x.poster ?? null, asFile: !!x.asFile }] : []));
    const level = quality.take();
    picked = [];
    atBottom = true;
    const quoted = replyTo;
    const reply = quoted?.id;
    const batch = files.length > 1 ? crypto.randomUUID() : undefined;
    // A refused file (or the text after it) brings the quote back, as a refused text does.
    await replyKeeping(quoted, () => replyTo, () => editing, (m) => (replyTo = m), async () => {
      for (const [i, f] of files.entries()) {
        try {
          // A file of «Файл» goes as it is; any other at the level of this sending.
          await chatStore.sendFile(f.path, !reply && i === files.length - 1 ? text : undefined, batch ? { id: batch, pos: i } : undefined, levelOf(f, level), f.poster, fmt);
          // The runtime gave away the photo it made: the same file picked again is asked of, and made, again.
          photoPlans.sent(f.path);
        } catch (e) {
          // What did not leave waits again, a file of «Файл» still marked so.
          picked = files.slice(i).map(({ poster, asFile, ...file }) => ({ key: ++pickSeq, file, poster, ...(asFile ? { asFile } : {}) }));
          quality.restore(level);
          throw e;
        }
      }
      if (reply && text) await chatStore.send(text, reply, fmt);
    });
  }

  function openMenu(e: MouseEvent, m: MessengerMessage, album?: MessengerMessage[]) {
    e.preventDefault();
    menuMore = false;
    menuReact = false;
    // Under the bubble, so the message stays seen; a long press has no
    // target, so the bubble is looked up by the message's line or cell.
    const own = e.currentTarget instanceof Element ? e.currentTarget.closest('.bubble') : null;
    const line = own ? null : scroller?.querySelector(`[data-mid="${m.id}"]`);
    const bub = own ?? line?.querySelector('.bubble') ?? line?.closest('.bubble');
    let x = e.clientX, y = e.clientY, over: number | undefined;
    if (bub) {
      const r = bub.getBoundingClientRect();
      x = Math.min(Math.max(e.clientX, r.left), r.right);
      y = r.bottom + 4;
      over = r.top;
    }
    menu = { open: true, x, y, over, m, target: reactionTarget(m, album), caption: editTarget(m, album), album: album ?? null };
  }

  /** The buttons of a hovered message: «Ещё» opens its menu under the button, «Реакция» the reactions over it. */
  function hoverActions(m: MessengerMessage, album?: MessengerMessage[]) {
    const at = (el: HTMLElement, below: boolean) => {
      const r = el.getBoundingClientRect();
      return below ? { x: r.left, y: r.bottom + 4 } : { x: r.left + r.width / 2, y: r.top };
    };
    const target = reactionTarget(m, album);
    const fit = fitOf(m, album);
    return {
      more: (el: HTMLElement) => {
        const { x, y } = at(el, true);
        menuMore = false;
        menuReact = false;
        menu = { open: true, x, y, m, target, caption: editTarget(m, album), album: album ?? null };
      },
      forward: fit.length ? () => openForward(fit) : undefined,
      react: reactable(target) && !filtering
        ? (el: HTMLElement) => {
            const { x, y } = at(el, false);
            menuMore = false;
            menuReact = true;
            menu = { open: true, x, y, m, target, caption: editTarget(m, album), album: album ?? null };
          }
        : undefined,
    };
  }
  /** The message (or an album's part) whose menu is open: its row is tinted. */
  const selectedId = $derived(menu.open && !phone ? menu.m?.id ?? null : null);

  /**
   * A message one may react to: it is there, it left this device, and this chat takes words from me.
   * Nothing in the chat with the bot of Veydan Cloud is one, a card or its words: the bot reads
   * nothing sent to it, and the runtime sends it no reaction («wait until it accepts», of a chat
   * that never had a request).
   */
  const reactable = (m: MessengerMessage | null): m is MessengerMessage =>
    !!m && !m.deleted && chat.can_send && !chat.bot && m.content_type !== 'system' && !m.bot_card && !m.id.startsWith('local:') && m.status !== 'failed' && m.review !== 'pending';

  function react(m: MessengerMessage, emoji: string) {
    menu.open = false;
    if (!reactionAllowed(m, emoji)) return;
    guard(() => chatStore.react(m.id, emoji));
  }

  function showMore() {
    menuMore = true;
    // The menu grows: a new place makes it measure itself and stay on screen.
    menu.y -= 0.01;
  }

  /** `smooth`: a jump within what is on screen; a chat just opened lands at once, before its pictures grow. */
  async function jumpTo(id: string, smooth = true) {
    const el = scroller?.querySelector(`[data-mid="${id}"]`);
    if (!el) return;
    el.scrollIntoView({ block: 'center', behavior: smooth ? 'smooth' : 'auto' });
    highlighted = id;
    setTimeout(() => { if (highlighted === id) highlighted = null; }, 1400);
  }

  /** Who a report of this message accuses and where; null for what cannot be reported (mine, the app's, the bot's). */
  function reportTarget(m: MessengerMessage): ReportTarget | null {
    if (m.direction !== 'in' || m.content_type === 'system' || m.bot_card || chat.bot) return null;
    if (isGroup) {
      return { accused: m.sender_pubkey, name: author?.(m.sender_pubkey) ?? chat.title, context: { t: 'group', group_id: chat.id.slice(6) }, messageId: m.id, canBlock: false };
    }
    if (!chat.peer_pubkey) return null;
    return { accused: chat.peer_pubkey, name: chat.title, context: { t: chat.mode === 'request_received' ? 'request' : 'dm' }, messageId: m.id, canBlock: chat.mode !== 'blocked' };
  }

  const items = $derived.by((): MenuEntry[] => {
    const m = menu.m;
    if (!m) return [];
    const own = m.direction === 'out';
    const list: MenuEntry[] = [];
    // What the search found is gone to, copied or forwarded; it is answered or changed where it stands.
    if (filtering) {
      if (m.deleted) return list;
      list.push({ label: $t('msg_search_go'), icon: 'arrow-right', onselect: () => goToFound(m.id) });
      if (hasText(m)) {
        list.push({ label: $t('common_copy'), icon: 'copy', onselect: () => copyText(m) });
        list.push({ label: $t('msg_select_text'), icon: 'cursor-text', onselect: () => openSelect(m) });
      }
      const fit = fitOf(m, menu.album);
      if (fit.length) list.push({ label: $t('msg_fwd_forward'), icon: 'forward', onselect: () => openForward(fit) });
      return list;
    }
    if (!m.deleted) {
      // A text on its way has no id the runtime knows yet: its words are copied, nothing else, until it is stored.
      if (isSending(m)) {
        if (hasText(m)) {
          list.push({ label: $t('common_copy'), icon: 'copy', onselect: () => copyText(m) });
          list.push({ label: $t('msg_select_text'), icon: 'cursor-text', onselect: () => openSelect(m) });
        }
        return list;
      }
      if (canReply(m)) list.push({ label: $t('msg_message_reply'), icon: 'reply', onselect: () => answer(m) });
      // An album goes, and is ticked, whole.
      const fit = fitOf(m, menu.album);
      if (fit.length) list.push({ label: $t('msg_fwd_forward'), icon: 'forward', onselect: () => openForward(fit) });
      list.push({ label: $t('msg_fwd_select'), icon: 'check', onselect: () => startChoosing(fit) });
      if (hasText(m)) {
        list.push({ label: $t('common_copy'), icon: 'copy', onselect: () => copyText(m) });
        list.push({ label: $t('msg_select_text'), icon: 'cursor-text', onselect: () => openSelect(m) });
      }
      const caption = menu.caption ?? m;
      if (canEdit(caption, chat.can_send)) list.push({ label: $t('common_edit'), icon: 'pencil', shortcut: !phone && lastEditable()?.id === caption.id ? '↑' : undefined, onselect: () => { replyTo = null; editing = caption; } });
      if (own && m.status === 'failed') list.push({ label: $t('common_retry'), icon: 'arrow-forward-up', onselect: () => guard(() => chatStore.retry(m.id)) });
      if (own && isGroup && m.seen_by?.length) {
        const { x, y } = menu;
        list.push({ label: $t('msg_seen_by', { n: String(m.seen_by.length) }), icon: 'eye', onselect: () => (seen = { open: true, x, y, who: [...m.seen_by] }) });
      }
      // The groups as a post's menu: the moderator's under its title, then all the red ones last, after one line.
      const extra = extraEntries?.(m) ?? [];
      const mod = extra.filter((e) => !isDanger(e));
      const danger = extra.filter(isDanger);
      if (mod.length) list.push({ type: 'separator' }, ...mod);
      // Anyone may report what another person wrote, not only a moderator; never a line of the app itself.
      const reported = reportTarget(m);
      if (reported) danger.push({ label: $t('msg_report'), icon: 'alert-triangle', danger: true, onselect: () => reportStore.open(reported) });
      danger.push({ label: $t('msg_message_delete_me'), icon: 'trash-2', danger: true, onselect: () => guard(() => chatStore.remove(m.id, false)) });
      // The author deletes for everyone; a moderator hides instead (the owner's decision 8) where the core keeps marks, and removes where it does not.
      if (own || canModerate?.(m)) danger.push({ label: $t("msg_message_delete_all"), icon: "trash-2", danger: true, onselect: () => guard(() => chatStore.remove(m.id, true)) });
      if (list.length) list.push({ type: 'separator' });
      list.push(...danger);
    }
    return list;
  });

  const systemLine = (m: MessengerMessage) => m.text === KEY_LINE_TEXT && m.id.startsWith('pq-key:') ? $t('msg_pq_key_changed') : systemText?.(m) ?? $t(`msg_sys_${m.text}` as "msg_sys_request_sent", { name: chat.title });
</script>

{#snippet readers()}
  <div class="readers">
    {#each seen.who as pk (pk)}
      <div class="reader"><Avatar url={nameStore.picture(pk)} label={nameStore.label(pk)} seed={pk} size={24} /><span>{nameStore.label(pk)}</span></div>
    {:else}
      <div class="reader">{$t('msg_seen_by_none')}</div>
    {/each}
  </div>
{/snippet}

{#snippet quick()}
  {#if menu.target}<QuickReactions message={menu.target} more={menuMore} onmore={showMore} onreact={(e) => menu.target && react(menu.target, e)} />{/if}
{/snippet}

{#snippet attachment(m: MessengerMessage)}
  <MediaBubble message={m} />
{/snippet}

<!-- While choosing, a row is a tick: a tap on it ticks it and reaches nothing inside (a picture, a link, a card). -->
{#snippet chooser(key: string, row: Snippet)}
  {#if choosing}
    {@const u = units.find((x) => x.key === key)}
    {@const on = !!u && u.ids.every((id) => chosenSet.has(id))}
    <div class="pickable" class:on role="checkbox" aria-checked={on} aria-disabled={!u || (!on && atLimit)} aria-label={$t('msg_fwd_select')} tabindex={u ? 0 : -1}
      onclickcapture={(e) => { e.preventDefault(); e.stopPropagation(); tickUnit(u, e.shiftKey); }}
      onkeydown={(e) => { if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); tickUnit(u, e.shiftKey); } }}>
      <span class="pick-tick" class:on class:none={!u} class:dim={!on && atLimit} aria-hidden="true">{#if on}<Icon name="check" size={13} />{/if}</span>
      <div class="pick-row">{@render row()}</div>
    </div>
  {:else}
    {@render row()}
  {/if}
{/snippet}

<!-- What the search found: a tap on a row goes to it in the conversation. -->
{#snippet pressable(messageId: string, row: Snippet)}
  <div class="found-row" role="button" tabindex="0" aria-label={$t('msg_search_go')} aria-busy={reaching}
    onclick={(e) => pressFound(e, messageId)}
    onkeydown={(e) => { if ((e.key === 'Enter' || e.key === ' ') && e.target === e.currentTarget) { e.preventDefault(); void goToFound(messageId); } }}>
    {@render row()}
  </div>
{/snippet}

{#snippet bubble(item: Extract<TimelineItem, { type: "bubble" }>)}
  {#snippet row()}
    <MessageBubble message={item.message} first={item.first} last={item.last} showAuthor={item.showAuthor} peerTitle={chat.title} {author} highlighted={highlighted === item.message.id}
      onmenu={choosing ? (e) => e.preventDefault() : openMenu} onreplyclick={filtering ? goToFound : jumpTo} onretry={(m) => guard(() => chatStore.retry(m.id))} media={attachment} onreacterror={(e) => { refusedText = false; error = explain(e); }}
      onreply={!choosing && !filtering && canReply(item.message) ? () => answer(item.message) : undefined}
      actions={phone || choosing ? undefined : hoverActions(item.message)} selected={selectedId === item.message.id} mark={filtering ? asked : ''} {pqMarked} />
  {/snippet}
  {#if filtering}{@render pressable(item.message.id, row)}{:else}{@render chooser(item.id, row)}{/if}
{/snippet}

{#snippet album(item: Extract<TimelineItem, { type: "album" }>)}
  {@const who = item.messages[0].sender_pubkey}
  {#snippet row()}
    <AlbumBubble messages={item.messages} variant={item.variant} first={item.first} last={item.last} author={item.showAuthor && author ? author(who) : null} authorTint={tint(who)} {highlighted}
      onmenu={choosing ? (e) => e.preventDefault() : (e, m) => openMenu(e, m, item.messages)} onretry={(m) => guard(() => chatStore.retry(m.id))} onreacterror={(e) => { refusedText = false; error = explain(e); }}
      onreply={!choosing && !filtering && canReply(item.messages[item.messages.length - 1]) ? () => answer(item.messages[item.messages.length - 1]) : undefined}
      actions={phone || choosing ? undefined : hoverActions(item.messages[item.messages.length - 1], item.messages)} selected={!!selectedId && item.messages.some((p) => p.id === selectedId)} mark={filtering ? asked : ''} />
  {/snippet}
  {#if filtering}{@render pressable(item.messages[0].id, row)}{:else}{@render chooser(item.id, row)}{/if}
{/snippet}

{#snippet composerTools()}
  <AttachButton disabled={!sessionActive || !canAttach || !!editing} onfiles={attach} surface={isGroup ? 'group' : 'dm'} chatId={chat.id} onerror={(e) => (error = explain(e))} />
{/snippet}

{#snippet tray()}
  <!-- The picked files: one plate over the field. -->
  <div class="tray-row">
  <div class="tray">
    {#each picked as p (p.key)}
      {@const vid = videoLine(p) ?? photoLine(p)}
      {@const shown = pickShown(p)}
      <div class="pick" class:picture={!!shown}
        title={p.file ? [p.file.name, vid?.line || bytes(p.file.size, localeTag($locale)), vid?.note ? $t('msg_video_not_compressed_hint') : ''].filter(Boolean).join(' · ') : undefined}>
        {#if shown && p.file && p.file.kind === 'image' && !p.file.note && editable(p.file.name, p.file.mime)}
          <button class="pick-edit" onclick={() => editPicked(p.key)} aria-label={$t('imged_edit')} title={$t('imged_edit')}><img src={shown} alt={p.file.name} decoding="async" /></button>
        {:else if shown && p.file}<img src={shown} alt={p.file.name} decoding="async" />
        {:else if p.file}<Icon name={p.file.kind === "video" ? "video" : p.file.kind === "image" ? "image" : "file"} size={20} /><span class="pick-name">{p.file.name}</span>
        {:else}<Icon name="loader" size={18} />{/if}
        {#if vid}
          <!-- A video or a photo made smaller: its size and what it becomes at the level chosen (a photo's exact), or that a video goes as it is here; one line more, in the same badge. -->
          <span class="pick-size plan"><span>{vid.size}</span>{#if vid.to}<span>{vid.to}</span>{:else if vid.note}<span class="pick-note">{vid.note}</span>{:else if vid.pending}<span aria-hidden="true">&nbsp;</span>{/if}</span>
        {:else if p.file}<span class="pick-size">{bytes(p.file.size, localeTag($locale))}</span>{/if}
        <button class="unpick" tabindex="-1" onpointerdown={(e) => e.preventDefault()} onmousedown={(e) => e.preventDefault()} onclick={() => unpick(p.key)}
          aria-label={$t("msg_attach_remove")} title={$t("msg_attach_remove")}><Icon name="x" size={12} /></button>
      </div>
    {/each}
  </div>
  {#if pictures}<PhotoQualityPicker value={quality.value} onpick={(q) => (quality.value = q)} keepFocus videos={governedVideos} />{/if}
  </div>
{/snippet}

<section class="window" bind:this={windowEl} style:--bottom-h={`${bottomH}px`}>
  {#if dropOver}<div class="drop" aria-hidden="true"><Icon name="paperclip" size={22} /><span>{$t("msg_drop_here")}</span></div>{/if}
  <header class="head" class:phone class:glassfloat={!phone} class:on-glass={phone} class:veiled={!!selecting} bind:this={headEl}>
    {#if choosing}
      <button class="icon" onclick={stopChoosing} title={$t('msg_fwd_select_exit')} aria-label={$t('msg_fwd_select_exit')}><Icon name="x" size={18} /></button>
      <div class="chosen" aria-live="polite">{$t('msg_fwd_selected', { n: String(chosen.length) })}</div>
      <button class="icon" disabled={!chosenWords} onclick={copyChosen} title={$t('common_copy')} aria-label={$t('common_copy')}><Icon name="copy" size={18} /></button>
      <button class="icon" disabled={!chosen.length} onclick={deleteChosen} title={$t('common_delete')} aria-label={$t('common_delete')}><Icon name="trash-2" size={18} /></button>
      <button class="icon go" disabled={!chosen.length} onclick={() => openForward(chosen)} title={$t('msg_fwd_forward')} aria-label={$t('msg_fwd_forward')}><Icon name="forward" size={18} /></button>
    {:else}
    {#if onback}
      {#if phone}<button class="icon back" onclick={onback} aria-label={$t('common_back')}><Icon name="chevron-left" size={24} /></button>
      {:else}<button class="icon back narrow-only" onclick={onback} title={$t('common_back')}><Icon name="chevron-left" size={18} /></button>{/if}
    {/if}
    {#snippet identity()}
      <Avatar url={chat.picture} label={chat.title} seed={chat.peer_pubkey ?? chat.id} size={40} online={presence === 'online'} />
      <div class="who">
        <div class="title"><span class="t-name">{chat.title}</span>{#if chat.is_bot}<BotLabel official={chat.bot} />{/if}{#if chat.server_id && !phone}<ServerLabel server={chat.server_id} info />{/if}<PqMark mark={pqMark} applies={pqApplies} group={isGroup} verified={pqVerified} />{#if chat.is_muted}<span class="dim"><Icon name="bell-off" size={12} /></span>{/if}</div>
        <div class="sub">
                    {#if chat.server_id && phone}<ServerLabel server={chat.server_id} size="icon" info />{/if}
          <span class="sub-text">{#if !sessionActive}{$t('msg_chat_locked')}
          {:else if link === 'lost'}<span class="offline">{$t('msg_chat_offline')}</span>
          {:else if link === 'waiting'}<span class="offline">{$t('msg_chat_connecting')}</span>
          {:else if phone && transfers}<TransfersChip chatId={chat.id} phone line />
          {:else if subtitle}{@render subtitle()}
          {:else if typing}<TypingLine />
          {:else if presenceText}<span class:online={presence === 'online'}>{presenceText}</span>
          {:else}<code>{chat.peer_npub ? `${chat.peer_npub.slice(0, 14)}…${chat.peer_npub.slice(-6)}` : ''}</code>{/if}</span>
        </div>
      </div>
    {/snippet}
    <!-- The face and the name open the panel about the chat (the header has no other button for it);
         a key opens it too. -->
    {#if ontitle}
      <div class="ident clickable" role="button" tabindex="0" onclick={() => ontitle?.()}
        onkeydown={(e) => { if ((e.key === 'Enter' || e.key === ' ') && e.target === e.currentTarget) { e.preventDefault(); ontitle?.(); } }}>
        {@render identity()}
      </div>
    {:else}
      <div class="ident">{@render identity()}</div>
    {/if}
    {#if !phone}<TransfersChip chatId={chat.id} />{/if}
    {#if actions}{@render actions()}{/if}
    <button class="icon search-btn" class:on={searching} aria-pressed={searching} onclick={() => (searching ? searchField?.focus() : openSearch())} title={$t('msg_search_open')} aria-label={$t('msg_search_open')}><Icon name="search" size={18} /></button>
    <button class="icon menu-btn" class:on={chatMenu.open} aria-expanded={chatMenu.open} aria-haspopup="menu" onclick={openChatMenu} title={$t("msg_chat_menu")}
      aria-label={menuCount > 0 ? `${$t("msg_chat_menu")}: ${menuCount}` : $t("msg_chat_menu")}><Icon name="more-vertical" size={18} />
      {#if menuCount > 0}<span class="menu-count" aria-hidden="true">{menuCount > 99 ? '99+' : menuCount}</span>{/if}</button>
    {/if}
  </header>

  {#if searching}
    <div class="search" class:phone role="search">
      <Icon name="search" size={16} />
      <input bind:this={searchField} bind:value={searchText} type="search" enterkeyhint="search" autocomplete="off" spellcheck="false" maxlength={64}
        placeholder={$t('msg_search_placeholder')} aria-label={$t('msg_search_placeholder')}
        onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); searchField?.blur(); } }} />
      {#if filtering && found}<span class="search-count" aria-hidden="true">{found.total}</span>{/if}
      <button class="icon" onclick={() => closeSearch()} title={$t('msg_search_close')} aria-label={$t('msg_search_close')}><Icon name="x" size={16} /></button>
    </div>
  {/if}

  {#if !isGroup}<RelationBanner {chat} busy={acting} onaction={act} />{/if}
  {#if banner}{@render banner()}{/if}

  <div class="scroll" class:phone class:glassfloat={!phone} bind:this={scroller} {onscroll} use:dismissKeyboard data-near-root>
    <div class="content" bind:this={content}>
    {#if filtering}
      {#if found?.partial}<div class="history-start" role="status">{$t('msg_search_indexing')}</div>{/if}
      {#if searchBusy && found?.messages.length}<div class="loading"><Icon name="loader" size={14} /></div>{/if}
      {#if !found}
        <div class="placeholder">{$t('loading')}</div>
      {:else if found.messages.length === 0}
        <div class="placeholder">
          <Icon name="search" size={22} />
          <p>{$t('msg_search_none')}</p>
          {#if restoringHere}
            <!-- The archive is bringing this chat back: its months come by themselves, the search follows them. -->
            <span class="ask-line" role="status"><Icon name="loader" size={14} />{$t('msg_search_restoring', { percent: String(archiveStore.percent) })}</span>
          {:else if asking}
            <span class="ask-line" role="status"><Icon name="loader" size={14} />{askLoaded > 0 ? $t(countKey('msg_search_asking', askLoaded, $locale), { n: String(askLoaded) }) : $t('msg_search_asking_start')}</span>
            <button class="btn btn-ghost btn-sm" onclick={cancelAsk}>{$t('common_cancel')}</button>
          {:else if serverEnd}
            <span>{$t('msg_search_server_end')}</span>
          {:else if canAsk}
            <button class="btn btn-ghost btn-sm" onclick={askServer}><Icon name="download" size={13} />{$t('msg_search_ask_server')}</button>
          {/if}
        </div>
      {:else}
        <Timeline messages={foundShown} many={isGroup} systemText={systemLine} {bubble} {album} />
      {/if}
    {:else}
    <ArchiveEarlier chatId={chat.id} />
    {#if earlierBusy}
      <!-- The past is being asked of the relays: it may take a few seconds. -->
      <div class="loading" role="status"><Icon name="loader" size={14} />{$t('msg_history_loading')}</div>
    {:else if chatStore.loadingOlder}<div class="loading"><Icon name="loader" size={14} /></div>
    {:else if showEarlier}
      <div class="earlier">
        <button class="btn btn-ghost btn-sm" onclick={loadEarlier}>
          <Icon name="arrow-up" size={13} />{$t('msg_mod_load_earlier')}
        </button>
      </div>
    {:else if historyEnd && !isGroup && !chatStore.hasMore && chatStore.messages.length > 0}
      <div class="history-start">{$t('msg_history_start')}</div>
    {/if}
    {#if chatStore.loading && chatStore.messages.length === 0}
      <div class="placeholder">{$t('loading')}</div>
    {:else if chatStore.messages.length === 0}
      <div class="placeholder">
        <Icon name="lock-check" size={22} />
        <p>{$t('msg_chat_empty')}</p>
        {#if chat.server_id && !isGroup}
          <!-- A private chat (one my card with a server opened, too) has nothing yet: where it lives, and that it is empty. -->
          <span>{$t('msg_srv_chat_empty_hint', { name: serverStore.nameOf(chat.server_id) || chat.server_id })}</span>
        {:else}
          <span>{$t('msg_chat_empty_hint')}</span>
        {/if}
      </div>
    {:else}
      <Timeline messages={timelineMessages} many={isGroup} systemText={systemLine} {bubble} {album} />
    {/if}
    {/if}
    </div>
  </div>

  {#if !atBottom}
    <button class="to-bottom" class:count={unseen > 0} onclick={() => { atBottom = true; scrollToBottom(); }} title={$t('msg_chat_to_bottom')}>
      <Icon name="chevrons-down" size={18} />
      {#if unseen > 0 && !searching}<span>{$t(countKey('msg_new_count', unseen, $locale), { n: String(unseen) })}</span>{/if}
    </button>
  {/if}

  <div class="bottom" class:float={true} bind:clientHeight={bottomH}>
  {#if error}<div class="error-line">{error}</div>{/if}
  {#if wordCame}<div class="ready-line" role="status">{$t(refusedText ? 'msg_pq_word_came' : 'msg_pq_word_retry')}</div>{/if}

  {#if searching}
    <!-- Searching, nothing is written: how many the search found stands in the composer's place. -->
    {#if filtering && found}<div class="found-line" role="status">{$t(countKey('msg_search_matches', found.total, $locale), { n: String(found.total) })}</div>{/if}
  {:else if chat.can_send}
    <Composer bind:this={composer} {replyTo} {editing} peerTitle={chat.title} disabled={!sessionActive} draftKey={chat.id} autofocus={!phone} oneditlast={editLast} onrecording={record} canRecord={canAttach}
      oncancel={() => { replyTo = null; editing = null; }} onsend={send} tools={composerTools} {attached} attachments={picked.length ? tray : undefined}
      onpastefiles={attachFiles} onpasteclipboard={attachClipboard} canattach={canAttachNow} commands={botCommands} />
  {:else if footer}
    {@render footer()}
  {:else}
    <div class="no-composer"><Icon name="lock-square-rounded" size={13} />{$t("msg_chat_cannot_send")}</div>
  {/if}
  </div>
</section>

<MediaViewer onedit={canAttachNow ? editViewed : undefined} />
<ForwardDialog bind:open={forward.open} chatId={chat.id} ids={forward.ids} onforwarded={stopChoosing} />
<SelectTextDialog message={selecting} author={isGroup ? author : undefined} clear={headEl} area={phone ? null : windowEl} onclose={() => (selecting = null)} />
<ContextMenu bind:open={menu.open} x={menu.x} y={menu.y} over={menuReact ? undefined : menu.over} items={menuReact ? [] : items} place={menuReact ? 'above' : 'point'} width={menuReact ? undefined : "288px"} header={reactable(menu.target) && !filtering ? quick : undefined} onclose={() => (menu.open = false)} />
<ContextMenu bind:open={seen.open} x={seen.x} y={seen.y} items={[]} header={readers} onclose={() => (seen.open = false)} />
<ContextMenu bind:open={chatMenu.open} x={chatMenu.x} y={chatMenu.y} items={chatItems} width={menuWidth ? `${menuWidth}px` : undefined} onclose={() => (chatMenu.open = false)} />

<style>
  .window { position: relative; display: flex; flex-direction: column; height: 100%; min-height: 0; background: transparent; }
  /* Files over the chat: the whole of it takes them. */
  .drop {
    position: absolute; inset: var(--sp-2); z-index: 40; pointer-events: none;
    display: flex; flex-direction: column; align-items: center; justify-content: center; gap: var(--sp-2);
    border: 2px dashed var(--accent-border); border-radius: var(--radius-card);
    background: color-mix(in srgb, var(--accent-tint) 70%, transparent); color: var(--accent-text-2);
    font-size: var(--fs-md); font-weight: var(--fw-semibold);
    -webkit-backdrop-filter: blur(6px); backdrop-filter: blur(6px);
  }
  /* The head as the feed's (FeedHeader): the cover 40, the name 16 bold, the line under it 13; buttons 36 with icons 18. */
  .head { display: flex; align-items: center; gap: var(--sp-3); padding: var(--sp-3) var(--sp-4) var(--sp-3) var(--sp-5); border-bottom: 1px solid var(--pane-border); background: var(--pane-head); flex-shrink: 0; min-height: 68px; box-sizing: border-box; }
  /* The phone: the head floats inset as glass, the conversation runs under it, as a channel's and a group's; its back is the chevron of every phone screen.
     Over the conversation's own layers, under the info panel that lies over it (WithInfo): the base's plus two. */
  .head.phone {
    position: relative; z-index: calc(var(--z-base) + 2); box-sizing: border-box;
    width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin: var(--sp-2) auto 0; min-height: 56px; padding: 0 var(--sp-1); border: 1px solid var(--pane-strong-border); border-radius: var(--radius-bar); background: color-mix(in srgb, var(--glass-bar) 60%, transparent); box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
    --edge-l: var(--sp-3); --edge-r: var(--sp-3); --edge-t: var(--sp-4);
  }
  /* «Выбрать текст» open where the head draws no glass: the conversation under it is not
     to be read through its fill (the window blurs all but the head). */
  @media (prefers-reduced-transparency: reduce) { .head.phone.veiled { background: var(--bg-2); } }
  @supports not ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px))) { .head.phone.veiled { background: var(--bg-2); } }
  .head.phone { gap: var(--sp-2); }
  .head.phone .back { color: var(--text); }
  /* A wide window (core/ui/split): the list stands beside the chat, the arrow is not shown; onback stays for a deleted chat. */
  :global(.shell.wide) .head.phone .back { display: none; }
  .ident { display: flex; align-items: center; gap: var(--sp-3); min-width: 0; flex: 1; }
  .ident.clickable { cursor: pointer; border-radius: var(--radius-sm); }
  .ident.clickable:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  .who { display: flex; flex-direction: column; gap: 2px; min-width: 0; flex: 1; }
  .title { display: flex; align-items: center; gap: 6px; font-weight: var(--fw-bold); font-size: var(--fs-md); line-height: var(--lh-tight); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .t-name { overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .dim { color: var(--text-3); display: inline-flex; }
  /* One line that ellipsizes before what stands right of it (the chip of transfers, ⋮): an npub does not wrap under it at 440 px.
     On a phone the server mark shares the row, its touch ring is not clipped. */
  .sub { display: flex; align-items: center; gap: var(--sp-1); min-width: 0; font-size: var(--fs-sm); color: var(--text-3); }
  .sub-text { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .sub code { font-family: var(--font-mono); }
  .offline { color: var(--warn-text); }
  .sub .online { color: var(--success-text); }
  .icon { border: none; background: none; color: var(--text-2); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; width: 36px; height: 36px; padding: 0; border-radius: var(--radius); }
  .icon:hover { color: var(--text); background: var(--surface-3); }
  .icon:disabled { opacity: 0.45; cursor: default; background: none; }
  .icon.go:not(:disabled) { color: var(--accent-text); }
  /* The header while choosing: how many, and what to do with them. */
  .chosen { flex: 1; min-width: 0; font-weight: var(--fw-bold); font-size: var(--fs-base); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  /* A row while choosing: its tick before it, the whole row takes the tap. */
  .pickable { display: flex; align-items: center; gap: var(--sp-1); padding-inline-start: var(--sp-3); cursor: pointer; user-select: none; -webkit-user-select: none; border-radius: var(--radius-sm); }
  .pickable[aria-disabled='true']:not(.on) { cursor: default; }
  .pickable.on { background: var(--accent-bg); }
  .pickable:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: -2px; }
  .pick-row { flex: 1; min-width: 0; }
  .pick-tick {
    flex-shrink: 0; width: 22px; height: 22px; border-radius: 50%; border: 1.5px solid var(--text-3);
    display: inline-flex; align-items: center; justify-content: center; color: var(--on-accent); transition: opacity var(--dur-fast) var(--ease);
  }
  .pick-tick.on { background: var(--accent); border-color: var(--accent); }
  .pick-tick.dim { opacity: 0.3; }
  .pick-tick.none { visibility: hidden; }
  .icon:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  .head .icon { flex-shrink: 0; width: 36px; height: 36px; padding: 0; align-items: center; justify-content: center; border-radius: var(--radius); }
  .head.phone .icon, .head.phone :global(.wrap > .icon) { width: 40px; height: 40px; border-radius: var(--radius-md); }
  .menu-btn { position: relative; }
  /* While its menu is open the ⋮ stays lit. */
  .menu-btn.on { background: var(--surface-2); color: var(--text); }
  /* The count on ⋮ is the primitive .menu-count of base.css, on the button's upper right corner, on computer and phone alike. */
  /* A computer, as a phone: the head a plate of glass in the field's column (720, 12 from a narrow panel's edges), the conversation runs under it (64: its 58 and its 8 of margin). */
  .head.glassfloat {
    position: relative; z-index: calc(var(--z-base) + 2); box-sizing: border-box;
    width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin: var(--sp-2) auto 0; height: 58px; min-height: 58px; padding: 0 var(--sp-3) 0 var(--sp-4);
    border: 1px solid var(--pane-strong-border); border-radius: var(--radius-bar); background: color-mix(in srgb, var(--glass-bar) 60%, transparent);
    box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
  }
  @media (pointer: coarse) {
    .head { padding-inline: var(--sp-2); gap: var(--sp-2); }
    .to-bottom { height: 44px; min-width: 44px; }
  }
  .narrow-only { display: none; }
  @media (max-width: 860px) { .narrow-only { display: inline-flex; } }
  .scroll { flex: 1; min-height: 0; overflow-y: auto; padding: var(--sp-3) 0 calc(var(--sp-3) + var(--bottom-h, 0px)); display: flex; flex-direction: column; }
  /* Under a banner the messages dissolve at its edge; right under the head they run behind its glass (64: its 56 and its margin). The scroller is a layer of its own: a message's own layers stay under the glass, which then blurs them. */
  .scroll.phone { isolation: isolate; -webkit-mask-image: linear-gradient(to bottom, transparent, black var(--sp-5)); mask-image: linear-gradient(to bottom, transparent, black var(--sp-5)); }
  .head.phone + .scroll.phone { margin-top: -64px; padding-top: calc(64px + var(--sp-3)); scroll-padding-top: 64px; -webkit-mask-image: linear-gradient(to bottom, transparent var(--sp-1), black var(--sp-3)); mask-image: linear-gradient(to bottom, transparent var(--sp-1), black var(--sp-3)); }
  .bottom { flex-shrink: 0; }
  /* A computer's scrollbar takes 12 on the right (base.css). Its room is kept always (stable) and the same 12 is
     given on the left: the feed's column is then in the middle of the pane, as the head and the field are. */
  .scroll.glassfloat { isolation: isolate; scrollbar-gutter: stable; padding-left: 12px; }
  .head.glassfloat + .scroll.glassfloat { margin-top: -64px; padding-top: calc(64px + var(--sp-3)); scroll-padding-top: 64px; }
  .bottom.float { position: absolute; left: 0; right: 0; bottom: 0; }
  /* The conversation in the field's column, as the head (a chosen line ends at the column's edges). */
  .content { margin-top: auto; display: flex; flex-direction: column; flex-shrink: 0; width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin-inline: auto; }
  /* Nothing to show yet: the note stands in the middle. */
  .content:has(> .placeholder) { margin-bottom: auto; }
  .placeholder { margin: auto; display: flex; flex-direction: column; align-items: center; gap: var(--sp-2); color: var(--text-3); text-align: center; padding: var(--sp-6); }
  .placeholder p { margin: 0; color: var(--text-body); font-weight: var(--fw-semibold); font-size: var(--fs-sm); }
  .placeholder span { font-size: var(--fs-xs); max-width: 320px; line-height: var(--lh-base); }
  .placeholder .ask-line { display: inline-flex; align-items: center; gap: var(--sp-2); }
  .placeholder .ask-line :global(svg) { flex-shrink: 0; animation: spin 1.1s linear infinite; }
  .loading { display: flex; justify-content: center; align-items: center; gap: var(--sp-2); color: var(--text-3); padding: var(--sp-2); font-size: var(--fs-xs); }
  .loading :global(svg) { flex-shrink: 0; animation: spin 1.1s linear infinite; }
  .earlier { display: flex; justify-content: center; padding: var(--sp-2); }
  .history-start { text-align: center; color: var(--text-3); font-size: var(--fs-xs); padding: var(--sp-2); }
  /* To the bottom (design kit M10): 40, radius 10, glass; with «N новых» when new ones came. */
  .to-bottom {
    position: absolute; right: var(--sp-5); bottom: max(96px, calc(var(--bottom-h, 0px) + var(--sp-4))); height: 40px; min-width: 40px; padding: 0 var(--sp-2);
    gap: var(--sp-1); border-radius: var(--radius); border: 1px solid var(--glass-border); background: var(--glass-bg-raised);
    -webkit-backdrop-filter: var(--glass-filter); backdrop-filter: var(--glass-filter); box-shadow: var(--shadow-lg);
    color: var(--text-soft); font: inherit; font-size: var(--fs-sm); font-weight: var(--fw-semibold); cursor: pointer;
    display: inline-flex; align-items: center; justify-content: center; animation: to-bottom-in var(--dur-fast) var(--ease);
  }
  .to-bottom.count { padding: 0 var(--sp-3) 0 var(--sp-2); color: var(--accent-text); }
  .to-bottom:hover { color: var(--text); }
  @keyframes to-bottom-in { from { opacity: 0; transform: scale(0.9); } }
  @media (prefers-reduced-motion: reduce) { .to-bottom { animation: none; } }
  /* A computer: the conversation is open canvas (no pane under it), so the button stands at the right edge of the
     feed's column, over the field's send, not at the window's edge (the column's width as the head's and the field's). */
  @media (pointer: fine) {
    .to-bottom { right: calc((100% - min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3))))) / 2); }
  }
  /* Picked files above the field: pictures as they look, the rest by name. */
  .tray-row { display: flex; align-items: center; gap: var(--sp-3); min-width: 0; padding: var(--sp-2); border-radius: var(--radius-card); background: var(--pane-strong); border: 1px solid var(--pane-strong-border); }
  .tray { flex: 1; min-width: 0; display: flex; gap: var(--sp-2); overflow-x: auto; padding: 2px 0; }
  .pick {
    position: relative; flex-shrink: 0; width: 72px; height: 72px; border-radius: var(--radius-md); overflow: hidden;
    display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 4px; padding: 4px;
    background: var(--surface-2); border: 1px solid var(--border); color: var(--text-2);
  }
  .pick.picture { padding: 0; }
  .pick img { width: 100%; height: 100%; object-fit: cover; }
  .pick-edit { display: block; width: 100%; height: 100%; padding: 0; border: none; background: none; cursor: pointer; }
  .pick-edit:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: -2px; }
  .pick-name { max-width: 100%; font-size: var(--fs-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pick-size {
    position: absolute; left: 3px; bottom: 3px; max-width: calc(100% - 6px); padding: 0 4px; border-radius: var(--radius-pill);
    font-size: var(--fs-xs); line-height: var(--lh-snug); white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
    background: rgba(0, 0, 0, 0.55); color: #fff; pointer-events: none;
  }
  .pick:not(.picture) .pick-name { margin-bottom: 12px; }
  /* The badge of a video or of a photo made smaller: the size and what it becomes on one line each, the quiet word a step back. */
  .pick-size.plan { display: flex; flex-direction: column; border-radius: var(--radius-xs); }
  .pick-size.plan > span { overflow: hidden; text-overflow: ellipsis; }
  .pick-note { opacity: 0.8; }
  /* A file with no picture: its icon over the two lines; the name stays in the title. */
  .pick:not(.picture):has(.pick-size.plan) { justify-content: flex-start; padding-top: 10px; }
  .pick:not(.picture):has(.pick-size.plan) .pick-name { display: none; }
  .error-line { white-space: pre-line; }
  .unpick {
    position: absolute; top: 4px; right: 4px; width: 22px; height: 22px; padding: 0; border: none; border-radius: 50%; cursor: pointer;
    display: inline-flex; align-items: center; justify-content: center; background: rgba(0, 0, 0, 0.55); color: #fff;
  }
  /* The finger's room round the ×: out of the tile's corner, not over its middle — a tap on the middle of a picture opens the editor. */
  .unpick::before { content: ''; position: absolute; inset: -10px -10px -4px -4px; }
  /* The look of a system line of the timeline (content/Timeline.svelte `.system`). */
  .ready-line { padding: 6px var(--sp-4); font-size: var(--fs-xs); color: var(--accent-text); background: var(--accent-bg); border-top: 1px solid var(--bubble-in-border); }
  .error-line { padding: 6px var(--sp-4); font-size: var(--fs-xs); color: var(--danger-text); background: var(--danger-bg); border-top: 1px solid var(--danger-border); }
  .readers { display: flex; flex-direction: column; gap: var(--sp-1); max-height: 50vh; overflow-y: auto; }
  .reader { display: flex; align-items: center; gap: var(--sp-2); min-width: 0; color: var(--text); font-size: var(--fs-sm); }
  .reader span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  /* The field of the search under the head: a second plate of glass as the head's, of its width and edges, 8 under it, 40 high, on computer and phone alike. */
  .search {
    position: relative; z-index: calc(var(--z-base) + 2); box-sizing: border-box; display: flex; align-items: center; gap: var(--sp-2); flex-shrink: 0;
    width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin: var(--sp-2) auto 0; height: var(--search-h); padding: 0 var(--sp-1) 0 var(--sp-4);
    border: 1px solid var(--pane-strong-border); border-radius: var(--radius-bar); background: color-mix(in srgb, var(--glass-bar) 60%, transparent);
    box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter); color: var(--text-3);
  }
  .search.phone { padding-inline: var(--sp-3) var(--sp-1); }
  .search input { flex: 1; min-width: 0; height: auto; min-height: 0; border: none; outline: none; box-shadow: none; background: none; color: var(--text); font: inherit; font-size: var(--fs-base); padding: 0; }
  .search input::-webkit-search-cancel-button { display: none; }
  .search-count { flex-shrink: 0; font-size: var(--fs-sm); font-variant-numeric: tabular-nums; color: var(--text-3); }
  /* The cross 32, its finger's zone 44: it does not grow the plate. */
  .search .icon { position: relative; flex-shrink: 0; width: var(--control-h-sm); height: var(--control-h-sm); }
  .search .icon::before { content: ''; position: absolute; inset: -6px; }
  .search-btn.on { color: var(--accent-text); }
  /* A found message: the whole row takes the tap. */
  .found-row { cursor: pointer; border-radius: var(--radius-sm); }
  .found-row:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: -2px; }
  .found-line { display: flex; align-items: center; justify-content: center; padding: var(--sp-3); border-top: 1px solid var(--border); background: var(--surface); font-size: var(--fs-sm); font-weight: var(--fw-semibold); color: var(--text-2); }
  .bottom.float .found-line { margin: 0 var(--sp-2) var(--sp-2); border: 1px solid var(--pane-strong-border); border-radius: var(--radius-bar); background: color-mix(in srgb, var(--glass-bar) 60%, transparent); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter); }
  /* Nothing may be written: a plate in the field's place, of its height (52), shape and fill. */
  .no-composer {
    display: flex; align-items: center; justify-content: center; gap: 6px; box-sizing: border-box; width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); min-height: 52px; margin: 0 auto var(--sp-3); padding: 0 var(--sp-4);
    border: 1px solid var(--pane-strong-border); border-radius: var(--radius-bar); background: var(--pane-strong);
    box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter); font-size: var(--fs-xs); color: var(--text-2);
  }
</style>
