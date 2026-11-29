<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { onMount } from 'svelte';
  import { page } from '$app/state';
  import { split } from '$lib/core/ui/split.svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import Skeleton from '$lib/core/ui/Skeleton.svelte';
  import { messengerStore } from '../store.svelte';
  import { netState as netStateOf } from '../shared/net-state';
  import { chatStore } from '../chats/chatStore.svelte';
  import ChatList from '../chats/ChatList.svelte';
  import NewChatDialog from '../chats/NewChatDialog.svelte';
  import NewGroupDialog from "../groups/NewGroupDialog.svelte";
  import InvitesBar from "../groups/InvitesBar.svelte";
  import BridgeOffer from "../net/BridgeOffer.svelte";
  import { netStore } from '../net/netStore.svelte';
  import Onboarding from '../onboarding/Onboarding.svelte';
  import MobileFrame from './MobileFrame.svelte';
  import { BASE, chatHref, sectionItemHref } from './routes';
  import { chatSections } from '../seams/sections.svelte';
  import PushOffer from '../push/PushOffer.svelte';
  import { pushSeen, startPushBridge } from '../push/bridge';
  import type { MessengerChat } from '../api';
  import { markPhone } from '../shared/phone';
  import type { ChatSection } from '../chats/sections';
  import MeButton from './MeButton.svelte';

  /** The tab: the chats between two, the groups (the same list, of the groups only while nothing is typed), or a section a module gives. */
  let { kind = 'dm' }: { kind?: ChatSection | string } = $props();

  /** The section a module gives, when the tab is one (seams/sections: the channels). */
  const host = $derived(kind === 'dm' || kind === 'group' ? null : chatSections.get(kind));
  let creating = $state(false);

  markPhone();

  let query = $state('');
  /** A wide window (split) opens the search by the lens of the head; one column keeps the field always. */
  let searchOpen = $state(false);
  /** The cross and Esc: the text goes first; in a wide window an empty field then closes, as the computer's ListSearch. */
  function clearSearch() {
    if (query) query = '';
    else if (split.on) searchOpen = false;
  }
  let newChat = $state(false);
  let newGroup = $state(false);

  onMount(() => {
    // The list shown closes the chat left; beside an open chat (a wide window) the chat stays.
    if (!split.beside(page.url)) chatStore.close();
    messengerStore.refresh().catch(() => {});
    messengerStore.startListeners().catch(() => {});
    // The list shows what is new: the notification about direct messages
    // has done its work.
    startPushBridge().then(() => pushSeen()).catch(() => {});
  });

  const s = $derived(messengerStore.status);
  const connected = $derived(s?.runtime?.relays_connected ?? 0);
  const total = $derived(s?.runtime?.relays_total ?? 0);
  const netState = $derived(netStateOf(s?.runtime));
  const needsIdentity = $derived(messengerStore.needsOnboarding);

  // A row opens through the split: beside an open chat the next one takes its place (core/ui/split).
  const open = (c: MessengerChat) => split.open(chatHref(c.id));
  /** The row of a section open beside the list (a wide window); the chats' rows light by the open chat. */
  const shownRow = $derived(split.on && page.url.pathname === `${BASE}/item` ? page.url.searchParams.get('id') : null);
</script>

{#snippet lead()}
  <span class="net {netState}" title={$t(`msg_net_${netState}` as 'msg_net_on', { connected: String(connected), total: String(total) })}></span>
{/snippet}

<!-- The offers are the head of the list: they scroll away with the rows rather than stand over them. -->
{#snippet offers()}
  <div class="offers">
    <!-- One card at a time: the bridge first, the notifications once the bridge is answered. -->
    <BridgeOffer />
    {#if !netStore.toOffer}<PushOffer />{/if}
  </div>
{/snippet}

{#snippet actions()}
  {#if !needsIdentity && s?.runtime}
    {#if split.on}<button class="m-ibtn" class:on={searchOpen || !!query} onclick={() => (searchOpen = !searchOpen)} aria-label={$t('msg_chats_search')}><Icon name="search" size={22} /></button>{/if}
    <MeButton />
  {/if}
{/snippet}

<MobileFrame hubButton title={host ? $t(host.title) : kind === 'group' ? $t('msg_nav_groups') : $t('msg_nav_chats')} {lead} {actions} scroll={needsIdentity || !s?.runtime}>
  {#if !s}
    <Skeleton height={64} size={44} trailing />
  {:else if !s.compiled}
    <Notice tone="danger">{$t('msg_status_not_compiled')}</Notice>
  {:else if s.error}
    <Notice tone="danger">{$t('msg_status_error', { error: s.error })}</Notice>
  {:else if !s.enabled}
    <div class="note">{$t('msg_mobile_disabled')}</div>
  {:else if needsIdentity}
    <p class="intro">{$t('msg_intro')}</p>
    <Onboarding />
  {:else}
    {#if netState === 'locked' || netState === 'silent'}
      <div class="strip"><Notice tone="warn" role="status">{$t(`msg_net_${netState}` as 'msg_net_locked', { connected: '0', total: '0' })}</Notice></div>
    {/if}
    {#if !split.on || searchOpen || query}
      <div class="search">
        <Icon name="search" size={16} />
        <input type="search" bind:value={query} placeholder={$t('msg_chats_search')} spellcheck="false" enterkeyhint="search"
          {@attach (el: HTMLInputElement) => { if (split.on && searchOpen) el.focus(); }}
          onkeydown={(e) => { if (split.on && e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); clearSearch(); } }} />
        {#if query || (split.on && searchOpen)}<button class="clear" onclick={clearSearch} aria-label={$t('common_back')}><Icon name="x" size={14} /></button>{/if}
      </div>
    {/if}
    {#if host}
      {#if host.above}{@const Above = host.above}<Above />{/if}
    {:else if kind !== 'dm'}
      <InvitesBar />
    {/if}
    <ChatList {query} {kind} onopen={open} onopenfound={(c, q) => split.open(chatHref(c.id, q))} onopenrow={(id) => split.open(sectionItemHref(id))} selected={shownRow} top={!host && kind === 'dm' ? offers : undefined} />
    {#if host}
      <button class="m-fab" onclick={() => (creating = true)} aria-label={$t(host.newTitle)}><Icon name={host.newIcon} size={22} /></button>
    {:else if kind === 'group'}
      <button class="m-fab" onclick={() => (newGroup = true)} aria-label={$t('msg_groups_new')}><Icon name="users-plus" size={22} /></button>
    {:else}
      <button class="m-fab" onclick={() => (newChat = true)} aria-label={$t('msg_newchat_title')}><Icon name="message-circle-plus" size={22} /></button>
    {/if}
  {/if}
</MobileFrame>

<NewChatDialog bind:open={newChat} shortcuts onopened={() => { if (chatStore.activeId) void split.open(chatHref(chatStore.activeId)); }} />
<NewGroupDialog bind:open={newGroup} onopened={(id) => split.open(chatHref(id))} />
{#if host}{@const Create = host.create}<Create bind:open={creating} onopened={(id) => split.open(sectionItemHref(id))} />{/if}

<style>
  .net { width: 9px; height: 9px; border-radius: 50%; margin-left: 8px; background: var(--text-3); flex-shrink: 0; }
  .net.on { background: var(--success); box-shadow: 0 0 0 3px var(--success-bg); }
  .net.connecting { background: var(--warn-text); animation: pulse 1.4s ease-in-out infinite; }
  .net.lost { background: var(--danger); }
  @keyframes pulse { 50% { opacity: 0.35; } }
  .note { padding: var(--sp-6) var(--sp-4); text-align: center; color: var(--text-2); font-size: var(--fs-sm); line-height: var(--lh-base); }
  .intro { margin: 0; color: var(--text-2); font-size: var(--fs-sm); line-height: var(--lh-base); }
  .strip { padding: var(--sp-2) var(--sp-3) 0; flex-shrink: 0; }
  .search {
    display: flex; align-items: center; gap: var(--sp-2); margin: var(--sp-2) var(--sp-3); padding: 0 var(--sp-4); flex-shrink: 0;
    border: 1px solid var(--pane-strong-border); border-radius: var(--radius-pill); color: var(--text-3);
    /* The glass of the heads (.head.phone in ChatWindow, the owner, 2026-11-27): 60 % of --glass-bar, the pane's blur. */
    background: color-mix(in srgb, var(--glass-bar) 60%, transparent); box-shadow: var(--pane-highlight), var(--pane-shadow);
    -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
  }
  @supports not ((backdrop-filter: blur(1px)) or (-webkit-backdrop-filter: blur(1px))) { .search { background: var(--bg-2); } }
  /* The pill is the field: its border is the one focus mark. */
  .search:focus-within { border-color: var(--accent-border); }
  /* The pill is 40 (--search-h) with its frame of 1 on each side. */
  .search input { flex: 1; min-width: 0; border: none; border-radius: 0; background: none; outline: none; box-shadow: none; font: inherit; font-size: var(--search-fs); color: var(--text); height: calc(var(--search-h) - 2px); min-height: calc(var(--search-h) - 2px); padding: 0; }
  .search input::-webkit-search-cancel-button { display: none; }
  .clear { border: none; background: none; color: var(--text-3); display: inline-flex; padding: var(--sp-2); }
  /* Inside the list, whose own side gap (--sp-2) would add to the cards' margin: they keep the edge of the search. */
  .offers { margin: 0 calc(-1 * var(--sp-2)); }
  /* The shared «+» (.m-fab), in the corner of this frame rather than over the bottom bar. */
  .m-fab { position: absolute; right: var(--sp-4); bottom: var(--sp-4); --hit-r: var(--sp-4); }
  /* The list scrolls its last row out from under the «+»: the button (52), its offset and the list's own gap.
     The bar of sections lies under .content and holds the safe area itself. */
  :global(.list-wrap):has(~ .m-fab) { padding-bottom: calc(52px + var(--sp-4) + var(--sp-2)); }
</style>
