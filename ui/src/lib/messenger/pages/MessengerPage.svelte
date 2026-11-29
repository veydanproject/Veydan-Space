<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { onMount, tick, untrack } from 'svelte';
  import '../shared/emoji/font.css';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import ListSearch from './ListSearch.svelte';
  import Skeleton from '$lib/core/ui/Skeleton.svelte';
  import Avatar from '../contacts/Avatar.svelte';
  import { messengerStore } from '../store.svelte';
  import { netState as netStateOf } from '../shared/net-state';
  import { chatStore } from '../chats/chatStore.svelte';
  import Onboarding from '../onboarding/Onboarding.svelte';
  import ChatList from '../chats/ChatList.svelte';
  import NewChatDialog from '../chats/NewChatDialog.svelte';
  import DmChat from '../dm/DmChat.svelte';
  import GroupChat from "../groups/GroupChat.svelte";
  import NewGroupDialog from "../groups/NewGroupDialog.svelte";
  import InvitesBar from "../groups/InvitesBar.svelte";
  import BridgeOffer from "../net/BridgeOffer.svelte";
  import { netStore } from '../net/netStore.svelte';
  import { groupStore } from '../groups/groupStore.svelte';
  import { nameStore } from '../groups/names.svelte';
  import ContactList from '../contacts/ContactList.svelte';
  import ContactDetails from '../contacts/ContactDetails.svelte';
  import ContactAddForm from '../contacts/ContactAddForm.svelte';
  import ScanQrButton from '../invites/ScanQrButton.svelte';
  import MyQrButton from '../invites/MyQrButton.svelte';
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import SettingsView from './SettingsView.svelte';
  import { SETTINGS_TABS, SETTINGS_ICONS, settingsUi } from './settingsTab.svelte';
  import ReportHost from '../shared/ReportHost.svelte';
  import RequestsList from '../requests/RequestsList.svelte';
  import RequestView from '../requests/RequestView.svelte';
  import { requestStore, requestsUi } from '../requests/requestStore.svelte';
  import { profileLabel, type MessengerChat } from '../api';
  import { onChatOpened } from '../content/actions';
  import { paletteUi } from '../palette.svelte';
  import { chatKind } from '../chats/sections';
  import CallHistory from '../calls/CallHistory.svelte';
  import CallDetails from '../calls/CallDetails.svelte';
  import NewCallDialog from '../calls/NewCallDialog.svelte';
  import Dialer from '../calls/Dialer.svelte';
  import { callLog } from '../calls/callLog.svelte';
  import { chatSections } from '../seams/sections.svelte';
  import PaneResizer from '$lib/core/ui/PaneResizer.svelte';
  import { LIST_COVERS, LIST_DEFAULT, keepListWidth, keptListWidth, listKeyWidth, listMax, listWidth } from '$lib/core/ui/paneWidth';
  import { uiPrefs } from '../shared/uiPrefs.svelte';

  /**
   * The sections of the column: the chats between two (`chat`), the groups,
   * the journal of calls, the contacts, the settings, or the id of a section
   * a module gives (seams/sections: the channels).
   */
  type View = 'chat' | 'groups' | 'calls' | 'contacts' | 'settings' | (string & {});
  let view = $state<View>('chat');
  /** The section a module gives, when one is shown, and the row of it open. */
  const host = $derived(chatSections.get(view));
  let sectionChat = $state<string | null>(null);
  /** The dialog of a new row of a module's section, open, by section. */
  let creating = $state<Record<string, boolean>>({});
  // The module was switched off under its section: back to the chats.
  $effect(() => {
    if (!host && !['chat', 'groups', 'calls', 'contacts', 'settings'].includes(view)) untrack(() => { view = 'chat'; sectionChat = null; });
  });
  let query = $state('');
  let newChat = $state(false);
  let newGroup = $state(false);
  let newCall = $state(false);
  /** The chat whose calls the pane of «Звонки» shows. */
  let callChat = $state<string | null>(null);
  /** The row of the journal that opened it. */
  let callRow = $state<string | null>(null);
  /** The contact open in the pane of «Контакты» (its key), the search of their list, the dialog «Новый контакт». */
  let contactKey = $state<string | null>(null);
  let contactQuery = $state('');
  let addingContact = $state(false);
  const contact = $derived(contactKey ? (messengerStore.contacts.find((c) => c.pubkey === contactKey) ?? null) : null);

  /** The section a chat is listed in. */
  const sectionOf = (chatId: string): View => {
    const c = chatStore.chats.find((x) => x.id === chatId);
    return (c ? chatKind(c) : chatId.startsWith('group:') ? 'group' : 'dm') === 'group' ? 'groups' : 'chat';
  };
  const listView = $derived(view === 'chat' || view === 'groups');

  // The width of the list's column, dragged by its edge (PaneResizer):
  // words from 260 to 480 px, 350 by default; under 180 the column of
  // covers (72). One width per section, kept by the runtime (uiPrefs:
  // chats.list, groups.list, channels.list, calls.list, contacts.list) and
  // the same on every computer of mine; the settings keep their own column.
  // A window up to 860 px shows the list or the conversation, as before.
  const listKey = $derived(view === 'settings' ? null : view === 'chat' ? 'chats.list' : `${view}.list`);
  let shellWidth = $state(0);
  let windowWidth = $state(0);
  const narrow = $derived(windowWidth > 0 && windowWidth <= 860);
  /** The width while it is dragged, before it is kept. */
  let liveList = $state<number | null>(null);
  const listMaxPx = $derived(listMax(shellWidth));
  const keptList = $derived(listKey ? keptListWidth(liveList ?? uiPrefs.width(listKey), listMaxPx) : LIST_DEFAULT);
  // The requests of strangers have no covers: their list shows at the usual width while it is open.
  const listW = $derived(keptList === LIST_COVERS && view === 'chat' && requestsUi.shown ? LIST_DEFAULT : keptList);
  const covers = $derived(!!listKey && !narrow && listW === LIST_COVERS);
  let col = $state<HTMLElement | null>(null);

  function commitList(px: number | null) {
    liveList = null;
    if (listKey) uiPrefs.set(listKey, px == null ? null : keepListWidth(px));
  }

  /** The search of a list: open by its lens (or while it holds words); another section closes it, its words gone. */
  let searchOpen = $state(false);
  $effect(() => {
    void view;
    untrack(() => { searchOpen = false; query = ''; contactQuery = ''; });
  });

  /** The search of the covers: the column takes its usual width, the field the focus. */
  async function openSearch() {
    searchOpen = true;
    commitList(null);
    await tick();
    col?.querySelector<HTMLInputElement>('.search input')?.focus();
  }

  // The covers show the banners over the list (the invitations, the offer of a bridge) as an icon each; a press
  // gives the column its usual width, where the banner is. A module's banner (host.above) is not drawn in the
  // covers: its section tells what it holds (aboveSummary), an icon and its words.
  const groupInvitesWords = $derived(groupStore.invites.map((i) => `${i.name} · ${$t('msg_group_invited_by', { name: nameStore.label(i.peer) })}`).join('\n'));

  // The journal is looked at while its section is shown: its missed calls are no longer new.
  $effect(() => {
    const on = view === 'calls';
    untrack(() => callLog.show(on).catch(() => {}));
  });
  $effect(() => () => { callLog.shown = false; });

  onMount(() => {
    messengerStore.refresh().catch(() => {});
    messengerStore.startListeners().catch(() => {});
  });
  // A link from outside the module asks for a pane (`?view=settings`: the page «Account»).
  onMount(() => {
    const asked = new URLSearchParams(window.location.search).get('view');
    if (asked === 'settings' || asked === 'contacts' || asked === 'groups' || asked === 'calls' || (asked && chatSections.get(asked))) view = asked;
    const open = new URLSearchParams(window.location.search).get('open');
    if (open && chatSections.get(view)) sectionChat = open;
  });
  // A chat opened from elsewhere (a link, a notification) is shown here, in its section.
  // A row of a module's section (a notice of a channel) opens in that section.
  onMount(() => onChatOpened((id) => {
    const host = chatSections.ofChat(id);
    if (host) { view = host.id; sectionChat = id; } else view = sectionOf(id);
  }));

  const s = $derived(messengerStore.status);
  const connected = $derived(s?.runtime?.relays_connected ?? 0);
  const total = $derived(s?.runtime?.relays_total ?? 0);
  const netState = $derived(netStateOf(s?.runtime));

  /** A chat of the list: a search finds either kind, and the list stays where it is. */
  function openChat(c: MessengerChat) {
    if (!listView) view = sectionOf(c.id);
    chatStore.open(c.id).catch(() => {});
  }

  /** «Написать» of the journal: the chat, in its section. */
  function writeTo(chatId: string) {
    view = sectionOf(chatId);
    callChat = null;
    chatStore.open(chatId).catch(() => {});
  }

  // A command of the palette asked for a dialog or a pane.
  $effect(() => {
    const r = paletteUi.request;
    if (!r) return;
    paletteUi.request = null;
    if (r === 'newChat') newChat = true;
    else if (r === 'newGroup') newGroup = true;
    else if (r === 'newCall') newCall = true;
    else show(r);
  });

  // The identity was removed from Settings: after the onboarding the chats come back, not that pane.
  $effect(() => {
    if (!messengerStore.identity && view === 'settings') view = 'chat';
  });

  // The rail shows the requests or the chats, and the pane a request or a
  // chat, never one of each: the requests open in the chat view with no
  // chat, and a chat opened from anywhere closes them.
  $effect(() => {
    if (requestsUi.shown) untrack(() => show('chat'));
  });
  $effect(() => {
    if (chatStore.activeId) untrack(() => requestsUi.close());
  });
  const request = $derived(requestsUi.shown ? requestStore.current : null);

  /** Accepted: the request is a chat now, shown as any other. */
  function accepted(chatId: string) {
    requestsUi.close();
    view = 'chat';
    chatStore.open(chatId).catch(() => {});
  }

  function show(v: View) {
    view = v;
    if (v !== 'calls') callChat = null;
    // The open chat stays only in its own section of the list.
    const open = chatStore.activeId;
    if (open && !((v === 'chat' || v === 'groups') && sectionOf(open) === v)) chatStore.close();
    if (v !== 'chat') requestsUi.close();
    if (!chatSections.get(v)) sectionChat = null;
  }
</script>

<svelte:window bind:innerWidth={windowWidth} />

<!-- The head of the covers: the head's own new, and the search (it widens the column). -->
{#snippet coversTop(add: () => void, addTitle: string, addIcon: string, search: string, searching: boolean)}
  <div class="covers-top">
    <button class="icon-btn create" onclick={add} title={addTitle} aria-label={addTitle}><Icon name={addIcon} size={18} /></button>
    <button class="icon" class:active={searching} onclick={openSearch} title={search} aria-label={search}><Icon name="search" size={18} /></button>
  </div>
{/snippet}

<!-- The lens of a column's head, before its new: it opens the search under the head. -->
{#snippet lens(label: string, searching: boolean)}
  <button class="icon-btn lupa" class:active={searchOpen || searching} onclick={() => (searchOpen = !searchOpen)} title={label} aria-label={label}><Icon name="search" size={18} /></button>
{/snippet}

<!-- A banner over the list, in the covers: its icon; a press widens the column to its usual width. -->
{#snippet coverBanner(icon: string, words: string)}
  <button class="list-cover banner" onclick={() => commitList(null)} title={words} aria-label={words}>
    <span class="banner-icon"><Icon name={icon} size={18} /></span>
  </button>
{/snippet}

{#if !s}
  <div class="page"><div class="skel"><Skeleton height={64} size={44} trailing /></div></div>
{:else if !s.compiled}
  <div class="page"><Notice tone="danger">{$t('msg_status_not_compiled')}</Notice></div>
{:else if s.error}
  <div class="page"><Notice tone="danger">{$t('msg_status_error', { error: s.error })}</Notice></div>
{:else if messengerStore.needsOnboarding}
  <div class="page">
    <div class="page-header">
      <h1>{$t('msg_title')}</h1>
    </div>
    <p class="page-sub">{$t('msg_intro')}</p>
    <Onboarding />
  </div>
{:else if s.runtime}
  <div class="page page--fill messenger">
    <div class="shell" bind:clientWidth={shellWidth} style:--list-w={listKey && !narrow ? `${listW}px` : null}>
      <!-- The sections of the messenger (the design kit's column): chats, groups, the host sections (channels), contacts, calls; settings and the network at its foot. -->
      <nav class="sections" aria-label={$t('msg_title')}>
        {#snippet badge(n: number)}
          {#if n > 0}<span class="count-pill sm sec-badge">{n > 99 ? '99+' : n}</span>{/if}
        {/snippet}
        <button class="sec" class:active={view === 'chat'} aria-current={view === 'chat' ? 'page' : undefined} onclick={() => show('chat')} title={$t('msg_nav_chats')}>
          <Icon name="message-circle" size={22} />
          {@render badge(chatStore.unreadOf('dm'))}
        </button>
        <button class="sec" class:active={view === 'groups'} aria-current={view === 'groups' ? 'page' : undefined} onclick={() => show('groups')} title={$t('msg_nav_groups')}>
          <Icon name="users" size={22} />
          {@render badge(chatStore.unreadOf('group'))}
        </button>
        {#each chatSections.hosts as h (h.id)}
          <button class="sec" class:active={view === h.id} aria-current={view === h.id ? 'page' : undefined} onclick={() => show(h.id)} title={$t(h.title)}>
            <Icon name={h.icon} size={22} />
            {@render badge(h.unread())}
          </button>
        {/each}
        <button class="sec" class:active={view === 'contacts'} aria-current={view === 'contacts' ? 'page' : undefined} onclick={() => show('contacts')} title={$t('msg_contacts_title')}>
          <Icon name="book-user" size={22} />
        </button>
        <button class="sec" class:active={view === 'calls'} aria-current={view === 'calls' ? 'page' : undefined} onclick={() => show('calls')} title={$t('msg_nav_calls')}>
          <Icon name="phone" size={22} />
          {#if callLog.missed > 0}<span class="count-pill sm danger sec-badge">{callLog.missed > 99 ? '99+' : callLog.missed}</span>{/if}
        </button>
        <span class="spacer"></span>
        <span class="sec-net" title={$t(`msg_net_${netState}` as 'msg_net_on', { connected: String(connected), total: String(total) })}>
          <span class="net {netState}"></span>{connected}/{total}
        </span>
        <!-- Me: my profile and the settings of the chat (the design kit's column ends with my avatar). -->
        <button class="sec me" class:active={view === 'settings'} aria-current={view === 'settings' ? 'page' : undefined} onclick={() => show('settings')} title={$t('msg_settings_title_full')} aria-label={$t('msg_settings_title_full')}>
          <Avatar url={messengerStore.ownProfile?.picture ?? null} label={profileLabel(messengerStore.ownProfile) || $t('msg_you')} seed={messengerStore.identity?.pubkey ?? null} size={36} />
        </button>
      </nav>
      <div class="col" bind:this={col}
        class:hidden-narrow={view === 'settings' || (view === 'contacts' ? !!contact : view === 'calls' ? !!callChat : host ? !!sectionChat : !listView || !!chatStore.active || !!request)}>
      {#if view === 'settings'}
      <!-- The settings (design kit): their sections in the list's column, the chosen one in the pane. -->
      <aside class="on-glass rail setnav">
        <h2 class="setnav-title">{$t('msg_settings_title_full')}</h2>
        <nav class="setnav-list">
          {#each SETTINGS_TABS as id (id)}
            <button class="setnav-item" class:active={settingsUi.tab === id} aria-current={settingsUi.tab === id ? 'page' : undefined} onclick={() => (settingsUi.tab = id)}>
              <Icon name={SETTINGS_ICONS[id]} size={18} />
              <span>{$t(`msg_settings_tab_${id}` as 'msg_settings_tab_profile')}</span>
            </button>
          {/each}
        </nav>
      </aside>
      {:else if view === 'contacts'}
      <aside class="on-glass rail">
        {#if covers}
          {@render coversTop(() => (addingContact = true), $t('msg_contacts_new'), 'user-plus', $t('msg_contacts_search'), !!contactQuery)}
        {:else}
        <div class="rail-head">
          <span class="rail-title">{$t('msg_contacts_title')}</span>
          <span class="spacer"></span>
          <ScanQrButton icon disabled={!s.runtime?.session_active} />
          <MyQrButton icon disabled={!s.runtime?.session_active} />
          {@render lens($t('msg_contacts_search'), !!contactQuery)}
          <button class="icon-btn create" onclick={() => (addingContact = true)} title={$t('msg_contacts_new')}><Icon name="user-plus" size={18} /></button>
        </div>
        {#if searchOpen || contactQuery}<ListSearch bind:value={contactQuery} placeholder={$t('msg_contacts_search')} onclose={() => (searchOpen = false)} />{/if}
        {/if}
        <ContactList query={contactQuery} selected={contactKey} onselect={(c) => (contactKey = c.pubkey)} {covers} />
      </aside>
      {:else if view === 'calls'}
      <aside class="on-glass rail">
        {#if covers}
          <!-- The journal has no search: the new call alone. -->
          <div class="covers-top">
            <button class="icon-btn create" onclick={() => (newCall = true)} title={$t('msg_calls_new')} aria-label={$t('msg_calls_new')}><Icon name="phone-plus" size={18} /></button>
          </div>
        {:else}
        <div class="rail-head">
          <span class="rail-title">{$t('msg_nav_calls')}</span>
          <span class="spacer"></span>
          <button class="icon-btn create" onclick={() => (newCall = true)} title={$t('msg_calls_new')}><Icon name="phone-plus" size={18} /></button>
        </div>
        {/if}
        <CallHistory {covers} selected={callChat ? callRow : null} onselect={(r) => { callChat = r.head.chat_id; callRow = r.key; }} onchat={writeTo} onnew={() => (newCall = true)} />
      </aside>
      {:else if host}
      <aside class="on-glass rail">
        {#if covers}
          {@render coversTop(() => (creating[host.id] = true), $t(host.newTitle), host.newIcon, $t('msg_chats_search'), !!query)}
          {@const summary = host.aboveSummary?.()}
          {#if summary}<div class="covers-banners">{@render coverBanner(summary.icon, summary.words)}</div>{/if}
        {:else}
        <div class="rail-head">
          <span class="rail-title">{$t(host.title)}</span>
          <span class="spacer"></span>
          {@render lens($t('msg_chats_search'), !!query)}
          <button class="icon-btn create" onclick={() => (creating[host.id] = true)} title={$t(host.newTitle)}><Icon name={host.newIcon} size={18} /></button>
        </div>
        {#if searchOpen || query}<ListSearch bind:value={query} placeholder={$t('msg_chats_search')} onclose={() => (searchOpen = false)} />{/if}
        {#if host.above}{@const Above = host.above}<Above />{/if}
        {/if}
        <ChatList {query} kind={host.id} selected={sectionChat} onopen={openChat} onopenrow={(id) => (sectionChat = id)} {covers} />
      </aside>
      {:else}
      <aside class="on-glass rail">
        {#if covers}
          {#if view === 'groups'}
            {@render coversTop(() => (newGroup = true), $t('msg_groups_new'), 'users-plus', $t('msg_chats_search'), !!query)}
            {#if groupStore.invites.length}<div class="covers-banners">{@render coverBanner('user-plus', groupInvitesWords)}</div>{/if}
          {:else}
            {@render coversTop(() => (newChat = true), $t('msg_newchat_title'), 'message-circle-plus', $t('msg_chats_search'), !!query)}
            {#if netStore.toOffer}<div class="covers-banners">{@render coverBanner('building-bridge', $t('msg_bridge_offer_title'))}</div>{/if}
          {/if}
          <ChatList {query} kind={view === 'groups' ? 'group' : 'dm'} onopen={openChat} covers />
        {:else}
        <div class="rail-head">
          <span class="rail-title">{view === 'groups' ? $t('msg_nav_groups') : $t('msg_nav_chats')}</span>
          <span class="spacer"></span>
          {#if !requestsUi.shown}{@render lens($t('msg_chats_search'), !!query)}{/if}
          {#if view === 'groups'}
            <button class="icon-btn create" onclick={() => (newGroup = true)} title={$t('msg_groups_new')} aria-label={$t('msg_groups_new')}><Icon name="users-plus" size={18} /></button>
          {:else}
            <button class="icon-btn create" onclick={() => (newChat = true)} title={$t('msg_newchat_title')} aria-label={$t('msg_newchat_title')}><Icon name="message-circle-plus" size={18} /></button>
          {/if}
        </div>
        {#if requestsUi.shown}
          <RequestsList onopen={(r) => (requestStore.selected = r.peer)} onback={() => requestsUi.close()} />
        {:else}
          {#if searchOpen || query}<ListSearch bind:value={query} placeholder={$t('msg_chats_search')} onclose={() => (searchOpen = false)} />{/if}
          {#if view === 'groups'}<InvitesBar />{:else}<BridgeOffer />{/if}
          <ChatList {query} kind={view === 'groups' ? 'group' : 'dm'} onopen={openChat} />
        {/if}
        {/if}
      </aside>
      {/if}
      {#if listKey && !narrow}
        <div class="col-edge">
          <PaneResizer value={listW} min={LIST_COVERS} max={listMaxPx} defaultValue={LIST_DEFAULT} side="left"
            oninput={(px) => (liveList = listWidth(px))} oncommit={commitList} snap={listKeyWidth} />
        </div>
      {/if}
      </div>

      <main class="on-glass pane" class:hidden-narrow={(listView && !chatStore.active && !request) || (view === 'calls' && !callChat) || (!!host && !sectionChat)}>
        {#if host}
          {#if sectionChat}
            {@const View = host.view}
            <View chatId={sectionChat} onback={() => (sectionChat = null)} onopen={(id) => (sectionChat = id)} />
          {:else}
            <div class="welcome empty-state">
              <div class="welcome-icon empty-icon"><Icon name={host.icon} size={24} /></div>
              <p>{$t(host.welcomeTitle)}</p>
              <span>{$t(host.welcomeText)}</span>
              <div class="welcome-actions">
                <button class="btn btn-primary" onclick={() => (creating[host.id] = true)}><Icon name={host.newIcon} size={18} />{$t(host.newTitle)}</button>
              </div>
            </div>
          {/if}
        {:else if view === 'calls'}
          {#if callChat}
            <div class="pane-scroll">
              <button class="back-narrow btn btn-ghost btn-sm" onclick={() => (callChat = null)}><Icon name="chevron-left" size={12} />{$t('common_back')}</button>
              <CallDetails chatId={callChat} onchat={writeTo} ongone={() => (callChat = null)} />
            </div>
          {:else}
            <div class="welcome empty-state">
              <div class="welcome-icon empty-icon"><Icon name="phone" size={24} /></div>
              <p>{$t('msg_calls_pick')}</p>
              <span>{$t('msg_calls_pick_text')}</span>
              <div class="welcome-actions">
                <button class="btn btn-primary" onclick={() => (newCall = true)}><Icon name="phone-plus" size={18} />{$t('msg_calls_new')}</button>
              </div>
            </div>
          {/if}
        {:else if view === 'contacts'}
          {#if contact}
            <div class="pane-scroll">
              <button class="back-narrow btn btn-ghost btn-sm" onclick={() => (contactKey = null)}><Icon name="chevron-left" size={12} />{$t('common_back')}</button>
              <ContactDetails {contact} onchat={(pubkey) => { show('chat'); chatStore.openPeer(pubkey).catch(() => {}); }}
                onopenchat={(chatId) => { show('chat'); chatStore.open(chatId).catch(() => {}); }} onremoved={() => (contactKey = null)} />
            </div>
          {:else}
            <div class="welcome empty-state">
              <div class="welcome-icon empty-icon"><Icon name="book-user" size={24} /></div>
              <p>{$t('msg_contacts_pick')}</p>
              <span>{$t('msg_contacts_text')}</span>
              <div class="welcome-actions">
                <button class="btn btn-primary" onclick={() => (addingContact = true)}><Icon name="user-plus" size={18} />{$t('msg_contacts_new')}</button>
              </div>
            </div>
          {/if}
        {:else if view === 'settings'}
          <header class="pane-head">
            <button class="back-narrow btn btn-ghost btn-sm" onclick={() => show('chat')}><Icon name="chevron-left" size={12} />{$t('common_back')}</button>
            <h2>{$t(`msg_settings_tab_${settingsUi.tab}` as 'msg_settings_tab_profile')}</h2>
          </header>
          <div class="pane-scroll">
            <SettingsView />
          </div>
        {:else if request}
          <RequestView {request} onback={() => (requestStore.selected = null)} onaccepted={accepted} ondone={() => (requestStore.selected = null)} />
        {:else if requestsUi.shown}
          <div class="welcome empty-state">
            <div class="welcome-icon empty-icon"><Icon name="user-question" size={24} /></div>
            <span>{$t('msg_req_pick')}</span>
          </div>
        {:else if chatStore.active?.kind === "group"}
          <GroupChat chat={chatStore.active} onback={() => chatStore.close()} />
        {:else if chatStore.active}
          <DmChat chat={chatStore.active} onback={() => chatStore.close()} />
        {:else if view === 'groups'}
          <div class="welcome empty-state">
            <div class="welcome-icon empty-icon"><Icon name="users" size={24} /></div>
            <p>{$t('msg_groups_welcome_title')}</p>
            <span>{$t('msg_groups_welcome_text')}</span>
            <div class="welcome-actions">
              <button class="btn btn-primary" onclick={() => (newGroup = true)}><Icon name="users-plus" size={18} />{$t('msg_groups_new')}</button>
            </div>
          </div>
        {:else}
          <div class="welcome empty-state">
            <div class="welcome-icon empty-icon"><Icon name="message-circle" size={24} /></div>
            <p>{$t('msg_welcome_title')}</p>
            <span>{$t('msg_welcome_text')}</span>
            <div class="welcome-actions">
              <button class="btn btn-primary" onclick={() => (newChat = true)}><Icon name="message-circle-plus" size={18} />{$t('msg_newchat_title')}</button>
            </div>
          </div>
        {/if}
      </main>
    </div>
  </div>
  <NewChatDialog bind:open={newChat} onopened={() => (view = 'chat')} />
  <NewGroupDialog bind:open={newGroup} onopened={() => (view = 'groups')} />
  <NewCallDialog bind:open={newCall} />
  {#each chatSections.hosts as h (h.id)}
    {@const Create = h.create}
    <Create bind:open={creating[h.id]} onopened={(id) => { view = h.id; sectionChat = id; }} />
  {/each}
  <Dialog bind:open={addingContact} title={$t('msg_contacts_new')} width="min(440px, calc(100vw - 24px))">
    <ContactAddForm stacked onadded={() => (addingContact = false)} />
  </Dialog>
  <Dialer />
  <ReportHost />
{/if}

<style>
  .skel { width: 352px; max-width: 100%; }
  .messenger { max-width: none; }
  /* Two floating panes 12 apart: the list and the conversation. */
  .shell {
    flex: 1; min-height: 0; display: grid; grid-template-columns: 72px var(--list-w, 352px) minmax(0, 1fr); gap: var(--sp-3);
  }
  /* The list's column; its edge lies in the gap after it. */
  .col { position: relative; display: flex; min-width: 0; min-height: 0; }
  .col > .rail { flex: 1; min-width: 0; }
  .col-edge { position: absolute; top: 0; bottom: 0; left: 100%; display: flex; }
  /* The column of covers: the head's new and the search over them. */
  .covers-top { display: flex; flex-direction: column; align-items: center; gap: var(--sp-2); align-self: center; padding: var(--sp-3) 0 var(--sp-2); margin-bottom: var(--sp-2); border-bottom: 1px solid var(--divider); }
  /* The banners over the list as covers: a round tile in the banner's tint, its icon in the accent. */
  .covers-banners { display: flex; flex-direction: column; align-items: center; gap: var(--sp-1); flex-shrink: 0; padding-bottom: var(--sp-1); }
  .banner-icon {
    width: 42px; height: 42px; border-radius: 50%; display: inline-flex; align-items: center; justify-content: center;
    background: var(--accent-tint); box-shadow: inset 0 0 0 1px var(--accent-tint-border); color: var(--accent-text);
  }
  .sections {
    display: flex; flex-direction: column; align-items: center; gap: var(--sp-1); min-height: 0; padding: var(--sp-3) 0;
    border-radius: var(--radius-pane); background: color-mix(in srgb, var(--glass-bar) 60%, transparent); border: 1px solid var(--pane-strong-border);
    box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
  }
  .sec {
    position: relative; display: inline-flex; align-items: center; justify-content: center; width: 44px; height: 44px; padding: 0;
    border: none; border-radius: var(--radius-md); background: none; color: var(--text-soft); cursor: pointer;
    transition: background var(--dur-fast), color var(--dur-fast);
  }
  .sec:hover { background: var(--surface-hover); color: var(--text); }
  .sec.active { background: var(--accent-bg); color: var(--accent-text); box-shadow: inset 0 0 0 1px var(--accent-border); }
  /* A section's count is the .count-pill of 18 (base.css) on the corner, in a ring of the chrome. */
  .sec-badge { position: absolute; top: 2px; right: 0; box-shadow: 0 0 0 2px var(--chrome); }
  .sec.me { width: 44px; height: 44px; border-radius: 50%; padding: 0; }
  .sec.me.active { box-shadow: 0 0 0 2px var(--accent); background: none; }
  .sec-net { display: inline-flex; align-items: center; gap: 4px; margin-bottom: var(--sp-1); font-size: var(--fs-xs); font-weight: var(--fw-semibold); color: var(--text-2); }
  .sec-net .net { margin-left: 0; }
  /* The column of sections and the list are the glass of the conversation's head (.head.glassfloat in ChatWindow, the
     owner, 2026-11-27): 60 % of --glass-bar, the strong edge, the pane's blur; solid --bg-2 where the system asks for
     less transparency or the engine draws no blur. */
  .rail { display: flex; flex-direction: column; min-height: 0; border-radius: var(--radius-pane); overflow: hidden; background: color-mix(in srgb, var(--glass-bar) 60%, transparent); border: 1px solid var(--pane-strong-border); box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter); }
  @media (prefers-reduced-transparency: reduce) { .sections, .rail { background: var(--bg-2); } }
  @supports not ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px))) { .sections, .rail { background: var(--bg-2); } }
  /* The column's head: a line of 36, 16 from the top and 16 to the first item, its buttons 36 with 8 between. */
  .rail-head { display: flex; align-items: center; gap: var(--sp-2); padding: var(--sp-4) var(--sp-3) var(--sp-4) var(--sp-4); min-height: 36px; box-sizing: content-box; }
  .rail-head .create { width: 36px; height: 36px; flex-shrink: 0; }
  .rail :global(.list-rows) { padding-top: 0; }
  /* One line in every language: the badge stays beside the name. */
  .rail-title { display: inline-flex; align-items: center; white-space: nowrap; flex-shrink: 0; font-weight: var(--fw-semibold); font-size: var(--fs-lg); line-height: var(--lh-tight); }
  .spacer { flex: 1; }
  /* The lens of the head: neutral, on the grey fill, of the new's size; marked while the search is open. */
  .rail-head .lupa {
    width: 36px; height: 36px; flex-shrink: 0; border: 0; border-radius: var(--radius); background: var(--surface-2); color: var(--text);
    display: inline-flex; align-items: center; justify-content: center; padding: 0;
  }
  .rail-head .lupa:hover, .rail-head .lupa.active { background: var(--surface-hover); }
  .net { width: 8px; height: 8px; border-radius: 50%; margin-left: 8px; background: var(--text-3); flex-shrink: 0; }
  .net.on { background: var(--success); box-shadow: 0 0 0 3px var(--success-bg); }
  .net.connecting { background: var(--warn-text); animation: pulse 1.4s ease-in-out infinite; }
  .net.lost { background: var(--danger); }
  .net.silent, .net.locked { background: var(--text-3); }
  @keyframes pulse { 50% { opacity: 0.35; } }
  .icon { border: none; background: none; color: var(--text-soft); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; width: 36px; height: 36px; padding: 0; border-radius: var(--radius); }
  .icon :global(.icon) { width: 18px; height: 18px; }
  .icon:hover { color: var(--text); background: var(--surface-hover); }
  .icon.active { color: var(--accent-text-2); background: var(--accent-tint); }
  .icon.accent { color: var(--accent-text-2); }
  /* The QR buttons of the contacts (their own components) lie on the same fill as the search lens. */
  .rail-head :global(.ibtn) { border: none; background: var(--surface-2); color: var(--text); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; width: 36px; height: 36px; padding: 0; border-radius: var(--radius); }
  .rail-head :global(.ibtn:hover:not(:disabled)) { color: var(--text); background: var(--surface-hover); }
  .rail-head :global(.ibtn:disabled) { opacity: 0.45; cursor: default; }
  /* The conversation's column is open canvas on the window, no plate (the owner, 2026-11-27): the navigation's columns
     are panes, the content is not. No blur of its own either: its head and its field are glass floating in it, and a
     blur inside a blur sees nothing of the feed under it in WebKit (the text read through the head on a computer). */
  .pane { min-width: 0; min-height: 0; display: flex; flex-direction: column; border-radius: var(--radius-pane); overflow: hidden; background: none; }
  /* The title is the column's line of 36, 16 from the top, 18 semibold, as Settings' .side-title. */
  .setnav { padding: var(--sp-4) var(--sp-2) var(--sp-3); gap: var(--sp-3); overflow-y: auto; }
  .setnav-title { min-height: 36px; display: flex; align-items: center; flex-shrink: 0; padding: 0 var(--sp-3); font-size: var(--fs-lg); font-weight: var(--fw-semibold); line-height: var(--lh-snug); }
  .setnav-list { display: flex; flex-direction: column; gap: 2px; }
  .setnav-item {
    display: flex; align-items: center; gap: var(--sp-3); width: 100%; min-height: 40px; padding: 0 var(--sp-3);
    border: 1px solid transparent; border-radius: var(--radius-md); background: none; color: var(--text-2);
    font: inherit; font-size: var(--fs-base); font-weight: var(--fw-semibold); text-align: left; cursor: pointer;
    transition: background var(--dur-fast), color var(--dur-fast);
  }
  .setnav-item:hover { background: var(--surface-hover); color: var(--text); }
  /* The chosen section: the accent fill with its line, the words white, the icon in the accent (design book). */
  .setnav-item.active { background: var(--accent-bg); border-color: var(--accent-border); color: var(--text); }
  .setnav-item.active :global(svg) { color: var(--accent-text); }
  .setnav-item:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  .pane-head {
    display: flex; align-items: center; gap: var(--sp-3); flex-shrink: 0; min-height: 64px; padding: 0 var(--sp-6);
    background: var(--pane-head); border-bottom: 1px solid var(--pane-border);
  }
  .pane-head h2 { margin: 0; font-size: var(--fs-xl); font-weight: var(--fw-bold); }
  .pane-scroll { flex: 1; min-height: 0; overflow-y: auto; padding: var(--sp-5); display: flex; flex-direction: column; gap: var(--sp-4); }
  .back-narrow { display: none; align-self: flex-start; }
  /* Nothing open: the empty state of the design system — its tile 56 in the accent, the title 18, the text 14. */
  .welcome { margin: auto; max-width: 380px; padding: var(--sp-6); }
  .welcome-icon { background: var(--accent-bg); color: var(--accent-text); }
  .welcome p { margin: 0; font-size: var(--fs-lg); font-weight: var(--fw-bold); color: var(--text); }
  .welcome span { max-width: none; font-size: var(--fs-base); line-height: var(--lh-base); color: var(--text-2); }
  .welcome-actions { display: flex; gap: var(--sp-2); flex-wrap: wrap; justify-content: center; }
  .welcome-actions .btn { gap: var(--sp-2); padding: 0 var(--sp-4); }

  @media (max-width: 860px) {
    .shell { grid-template-columns: 72px minmax(0, 1fr); }
    .hidden-narrow { display: none; }
    .back-narrow { display: inline-flex; }
  }
</style>
