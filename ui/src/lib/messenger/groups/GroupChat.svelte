<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  A group as a conversation: the chat window with the things only a chat
  of many has (who wrote, what happened to the group, moderation), and
  the panel with its members beside it.
-->
<script lang="ts">
  import { get } from 'svelte/store';
  import { locale, localeTag, t } from '$lib/core/i18n';
  import { membersKey } from '../i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import type { MenuEntry } from '$lib/core/ui/ContextMenu.svelte';
  import ChatWindow from '../dm/ChatWindow.svelte';
  import GroupInfo from './GroupInfo.svelte';
  import WithInfo from '../shared/WithInfo.svelte';
  import { groupStore } from './groupStore.svelte';
  import { nameStore } from './names.svelte';
  import { groupLine } from './lines';
  import { answersRequests, canApprove, canHide, canModerate, canSpam, hasModeration, isBannedGroup, isModerator, seesModeration } from './permissions';
  import type { ModerationTab } from './moderation/ModerationPanel.svelte';
  import ChoiceDialog from './moderation/ChoiceDialog.svelte';
  import { deviceZone, HIDE_SPANS, hideFrom, opensAt, zoneHint, type HideSpan } from './moderation/schedule';
  import { chatStore } from '../chats/chatStore.svelte';
  import { confirmStore } from '../shared/confirm.svelte';
  import { reportStore } from '../shared/report.svelte';
  import { onPhone } from '../shared/phone';
  import { messengerApi, messengerError, type MessengerChat, type MessengerMessage, type ModAction } from '../api';
  import { groupRefusal, moderationError } from './errors';
  import GroupCallButton from '../calls/GroupCallButton.svelte';
  import GroupCallBanner from '../calls/GroupCallBanner.svelte';
  import { groupCallStore } from '../calls/groupCallStore.svelte';
  import { typingStore } from '../typing/typingStore.svelte';
  import TypingLine from '../typing/TypingLine.svelte';

  interface Props {
    chat: MessengerChat;
    onback?: () => void;
  }
  let { chat, onback }: Props = $props();

  /** A phone: the calls are entries of the chat menu. */
  const phone = onPhone();
  let info = $state(false);
  /** The panel shows the moderation of the group. */
  let moderation = $state(false);
  /** Its tab, when the moderation is shown. */
  let modTab = $state<ModerationTab>('queue');

  /** The panel on the moderation, on the tab asked for. */
  function openModeration(tab: ModerationTab) {
    modTab = tab; moderation = true; info = true;
  }
  let error = $state('');
  let busy = $state(false);

  const group = $derived(groupStore.byChat(chat.id));
  const groupId = $derived(chat.id.slice(6));
  /** Who of the group writes now (a bot says it), by name: the line under the title says it while it lasts. */
  const typers = $derived(typingStore.inGroup(groupId).filter((k) => !nameStore.isMe(k)).map((k) => nameStore.label(k)));

  // The panel belongs to the group it was opened for.
  let last = '';
  $effect(() => {
    if (chat.id !== last) { last = chat.id; info = false; moderation = false; error = ''; }
    if (!groupStore.byChat(chat.id)) groupStore.refresh(chat.id.slice(6)).catch(() => {});
  });

  // The call on in the group, for its banner: the events tell of changes, the
  // runtime of what was on before the page heard any.
  let asked = '';
  $effect(() => {
    if (groupId === asked || group?.membership !== 'joined') return;
    asked = groupId;
    groupCallStore.load(groupId).catch(() => {});
  });

  const tr = (key: string, params?: Record<string, string>) => get(t)(key as 'msg_you', params);
  const author = (pubkey: string) => nameStore.label(pubkey);
  const systemText = (m: MessengerMessage) => { void $t; return groupLine(m, tr, author); };
  const explainError = (e: unknown) => {
    return groupRefusal(e, tr);
  };

  // What the chat itself may do is decided by the group, not by the row
  // of the chat list (which knows only whether I am in).
  const banned = $derived(isBannedGroup(chat));
  const view = $derived<MessengerChat>({ ...chat, title: group?.name || chat.title, can_send: !!group?.can_post && !banned });

  async function run(fn: () => Promise<unknown>) {
    error = ''; busy = true;
    try { await fn(); }
    catch (e) { error = explainError(e) ?? messengerError(e); }
    finally { busy = false; }
  }

  // ── What a moderator does with a message ────────────────────────────────

  const now = () => Math.floor(Date.now() / 1000);

  async function decide(a: ModAction) {
    error = ''; busy = true;
    try {
      await messengerApi.moderation.groupMod(groupId, a);
      // The events say the same a moment later; the one who decided sees it at once.
      await Promise.all([chatStore.reloadWindow(), groupStore.refresh(groupId)]);
    } catch (e) {
      error = moderationError(e, tr);
    } finally {
      busy = false;
    }
  }

  async function spam(m: MessengerMessage) {
    if (!(await confirmStore.ask($t('msg_mod_spam_confirm', { names: author(m.sender_pubkey) }), $t('msg_mod_spam'), true, 'ban'))) return;
    await decide({ t: 'spam', author: m.sender_pubkey, target: m.id });
  }

  let hiding = $state<{ open: boolean; author: string; span: string }>({ open: false, author: '', span: 'hour' });
  const hideOptions = $derived(HIDE_SPANS.map((v) => ({ value: v, label: $t(`msg_mod_hide_span_${v}` as 'msg_mod_hide_span_hour') })));

  async function hideAuthor() {
    const t0 = now();
    hiding.open = false;
    await decide({ t: 'hide_author', author: hiding.author, from: hideFrom(hiding.span as HideSpan, t0), to: t0 });
  }

  /** A moderator's entries of a message: a decision on one under review, else hiding. Never on my own; none on a core that keeps no marks. */
  function modEntries(m: MessengerMessage) {
    const list: MenuEntry[] = [];
    if (!hasModeration(group) || m.direction === 'out' || m.content_type === 'system') return list;
    // The moderator's group under its title (mockups c8.js); the verdict a pair of buttons.
    if (m.review === 'pending' && canApprove(group)) {
      list.push({ type: 'heading', label: $t('msg_mod_title'), icon: 'shield-check' });
      list.push({ type: 'pair', items: [
        { label: $t('msg_mod_approve'), icon: 'check', onselect: () => decide({ t: 'approve', target: m.id, version: m.version ?? m.id }) },
        { label: $t('msg_mod_reject'), icon: 'x', onselect: () => decide({ t: 'reject', target: m.id }) },
      ] });
      if (canSpam(group, m.sender_pubkey)) list.push({ label: $t('msg_mod_spam'), icon: 'ban', danger: true, onselect: () => spam(m) });
    } else if (canHide(group, m.sender_pubkey)) {
      list.push({ type: 'heading', label: $t('msg_mod_title'), icon: 'shield-check' });
      list.push({ label: $t('msg_mod_hide'), icon: 'eye-off', onselect: () => decide({ t: 'hide', targets: [m.id] }) });
      list.push({ label: $t('msg_mod_hide_author'), icon: 'user-off', onselect: () => { hiding = { open: true, author: m.sender_pubkey, span: 'hour' }; } });
    }
    return list;
  }

  /** On a core without marks a moderator removes for everyone, as before: the one operation of the log for it. */
  const moderate = (m: MessengerMessage) => !hasModeration(group) && canModerate(group, m.sender_pubkey);

  // ── Why I cannot write, and when that ends ─────────────────────────────

  const me = $derived(group?.members.find((m) => m.is_me) ?? null);

  /** `18:00`, `пт 08:00`, with the group's zone when it is not this device's. */
  function when(at: number, tz?: string): string | null {
    const o = opensAt(at, now(), localeTag($locale), tz);
    if (!o) return null;
    const zone = tz && tz !== deviceZone() ? ` (${tz})` : '';
    return `${o.day ? `${o.day} ` : ''}${o.time}${zone}`;
  }

  const mutedText = $derived.by(() => {
    if (!group?.muted) return null;
    const until = me?.muted_until ? when(me.muted_until) : null;
    return until ? $t('msg_mod_you_muted_until', { time: until }) : $t('msg_err_group_muted');
  });

  const closedText = $derived.by(() => {
    if (!group) return null;
    if (group.closed_until !== null && group.closed_until !== undefined) {
      const until = when(group.closed_until, group.schedule?.tz);
      return until ? $t('msg_mod_closed_until', { time: until }) : $t('msg_mod_closed');
    }
    // «Only admins» has no hour it opens at, so the core sends no time
    // for it: the mode itself is the word, for a member who may not post.
    if (group.membership === 'joined' && !group.can_post && !group.muted && group.post_mode === 'managers' && !isModerator(group)) return $t('msg_mod_closed');
    return null;
  });

  /** The zone of the hours is one this app does not know: the hours are read in UTC meanwhile. */
  const zoneText = $derived(group?.membership === 'joined' ? zoneHint(group) : null);

  // The group is read again when a timed mute or the closed hours end: no event tells of a clock.
  $effect(() => {
    const t0 = now();
    const ends = [group?.closed_until, group?.muted ? me?.muted_until : null].filter((x): x is number => !!x && x > t0 && x - t0 < 7 * 86400);
    if (!ends.length) return;
    const id = groupId;
    const timer = setTimeout(() => groupStore.refresh(id).catch(() => {}), (Math.min(...ends) - t0 + 1) * 1000);
    return () => clearTimeout(timer);
  });

  async function leave() {
    if (!(await confirmStore.ask($t('msg_group_leave_confirm', { name: view.title }), $t('msg_group_leave'), true, 'logout'))) return;
    await run(() => groupStore.act(groupId, { op: 'leave' }));
  }

  async function forget() {
    if (!(await confirmStore.ask($t('msg_group_forget_confirm', { name: view.title }), $t('msg_group_forget'), true, 'trash-2'))) return;
    await run(async () => {
      await groupStore.forget(groupId);
      chatStore.close();
      await chatStore.loadChats();
      onback?.();
    });
  }

  /** On a phone the header keeps its plate free: the calls are entries of its menu. */
  let callButton = $state<ReturnType<typeof GroupCallButton>>();

  /** What waits for the team (each to whom it is for): one count on ⋮, the rows at the top of its menu, as a channel's. */
  const waitingQueue = $derived(isModerator(group) && group?.queue ? group.queue : 0);
  const waitingAsks = $derived(answersRequests(group) ? group?.requests.length ?? 0 : 0);
  const waitingAll = $derived(waitingQueue + waitingAsks);
  /** The head's menu as a channel's: roomy, this wide. */
  const MENU_W = 288;

  const entries = $derived.by((): MenuEntry[] => {
    const list: MenuEntry[] = [];
    if (waitingQueue > 0) list.push({ label: $t('msg_mod_tab_queue'), badge: String(waitingQueue), icon: 'shield-check', onselect: () => openModeration('queue') });
    if (waitingAsks > 0) list.push({ label: $t('msg_group_requests'), badge: String(waitingAsks), icon: 'user-question', onselect: () => openModeration('requests') });
    if (list.length) list.push({ type: 'separator' });
    if (phone && callButton?.canStart()) {
      const blocked = !!callButton.startBlocked();
      list.push(
        { label: $t('msg_gcall_video_start'), icon: 'video', disabled: blocked, onselect: () => callButton?.start('video') },
        { label: $t('msg_gcall_start'), icon: 'phone', disabled: blocked, onselect: () => callButton?.start('audio') },
        { type: 'separator' },
      );
    }
    list.push({ label: $t('msg_group_info'), icon: 'users', onselect: () => { moderation = false; info = true; } });
    if (seesModeration(group)) {
      const tab: ModerationTab = answersRequests(group) && group.requests.length ? 'requests' : hasModeration(group) ? 'queue' : 'requests';
      list.push({ label: $t('msg_mod_title'), icon: 'shield-check', onselect: () => openModeration(tab) });
    }
    // A closed group is not reported again: the network has already acted.
    if (group && !banned) list.push({ label: $t('msg_report_group'), icon: 'alert-triangle', danger: true,
      onselect: () => reportStore.open({ target: 'group', accused: '', name: view.title, context: { t: 'group', group_id: groupId }, canBlock: false }) });
    if (group?.membership === 'joined' && group.my_role !== 'owner') list.push({ label: $t('msg_group_leave'), icon: 'logout', danger: true, onselect: leave });
    if (group && group.membership !== 'joined') list.push({ label: $t('msg_group_forget'), icon: 'trash-2', danger: true, onselect: forget });
    return list;
  });

  const membership = $derived(group?.membership ?? "joined");
</script>

{#snippet subtitle()}
  {#if typers.length}
    <TypingLine who={typers} />
  {:else if group}
    <span class="sub-line">
      <Icon name={group.kind === 'public' ? 'world' : 'lock-square-rounded'} size={11} />
      {$t(group.kind === 'public' ? 'msg_group_kind_public' : 'msg_group_kind_private')} ·
      {$t(membersKey(group.members.length), { n: String(group.members.length) })}
    </span>
  {/if}
{/snippet}

{#snippet actions()}
  <GroupCallButton bind:this={callButton} {chat} {group} menuStarts={phone} />
{/snippet}

{#snippet banner()}
  {#if banned}<div class="strip"><Notice tone="warn" role="status">{$t('msg_group_removed')}</Notice></div>{/if}
  {#if membership === 'joined'}<GroupCallBanner {groupId} />{/if}
  {#if group && group.undecrypted > 0 && membership === 'joined'}
    <div class="strip"><Notice tone="info" icon="key">{$t('msg_group_undecrypted', { n: String(group.undecrypted) })}</Notice></div>
  {/if}
  {#if group?.needs_update && membership === 'joined'}
    <div class="strip"><Notice tone="warn" icon="download">{$t('msg_mod_needs_update')}</Notice></div>
  {/if}
  {#if mutedText && membership === 'joined'}
    <div class="strip"><Notice tone="warn" icon="message-circle-off">{mutedText}</Notice></div>
  {/if}
  {#if zoneText}
    <div class="strip"><Notice tone="warn" icon="clock">{$t('msg_mod_schedule_tz_unknown', { tz: zoneText })}</Notice></div>
  {/if}
  {#if error}<div class="strip"><Notice tone="danger">{error}</Notice></div>{/if}
{/snippet}

{#snippet footer()}
  <div class="closed">
    <span>
      {#if banned}
        <Icon name="lock-square-rounded" size={13} />{$t('msg_group_removed_short')}
      {:else}
      <Icon name={membership === 'joining' || membership === 'requested' || (closedText && membership === 'joined') ? 'clock' : 'lock-square-rounded'} size={13} />
      {#if mutedText && membership === 'joined'}{mutedText}
      {:else if closedText && membership === 'joined'}{closedText}
      {:else}{$t(`msg_group_state_${membership}` as 'msg_group_state_left')}{/if}
      {/if}
    </span>
    {#if membership === 'requested' && group?.request_note}
      <span class="mine" title={group.request_note}>{$t('msg_group_request_mine', { note: group.request_note })}</span>
    {/if}
    {#if membership !== 'joined' && membership !== 'joining'}
      <button class="btn btn-ghost" disabled={busy} onclick={forget}>{$t('msg_group_forget')}</button>
    {/if}
  </div>
{/snippet}

{#snippet window()}
  <ChatWindow chat={view} {onback} {subtitle} {actions} {banner} {footer} {author} {systemText} chatEntries={entries} menuCount={waitingAll} menuWidth={MENU_W}
    extraEntries={modEntries} canModerate={moderate} moreHistory={membership === 'joined'} {explainError} ontitle={() => { moderation = false; info = !info; }} />
{/snippet}

{#snippet panel()}
  {#if group}
    <GroupInfo {group} bind:moderation bind:modTab onclose={() => (info = false)} onforgotten={() => { info = false; chatStore.close(); chatStore.loadChats().catch(() => {}); onback?.(); }} />
  {/if}
{/snippet}

<WithInfo open={info && !!group} chat={window} info={panel} />
<ChoiceDialog bind:open={hiding.open} bind:value={hiding.span} title={$t('msg_mod_hide_author_title', { name: hiding.author ? author(hiding.author) : '' })}
  options={hideOptions} cta={$t('msg_mod_hide')} danger {busy} onconfirm={hideAuthor} />

<style>
  /* Inline, not a flex box: in a narrow head (a phone) the line ellipsizes instead of turning into «…». */
  .sub-line :global(svg) { vertical-align: middle; }
  /* The plates over the feed (core/ui/Notice), as in a chat (RelationBanner). */
  .strip { width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); margin: var(--sp-2) auto 0; flex-shrink: 0; }
  .strip :global(.notice) { border-radius: var(--radius-bar); }
  .closed {
    /* A plate in the field's place, as ChatWindow's .no-composer: its height 52, shape and fill. */
    display: flex; align-items: center; justify-content: center; gap: var(--sp-3); flex-wrap: wrap; box-sizing: border-box; width: min(calc(744px - 2 * var(--col-gutter, var(--sp-3))), calc(100% - 2 * var(--col-gutter, var(--sp-3)))); min-height: 52px; margin: 0 auto var(--sp-3); padding: var(--sp-2) var(--sp-4);
    border: 1px solid var(--pane-strong-border); border-radius: var(--radius-bar); background: var(--pane-strong);
    box-shadow: var(--pane-highlight), var(--pane-shadow); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter); font-size: var(--fs-xs); color: var(--text-2);
  }
  /* A computer's button 32 (--control-h-sm) does not grow the plate past 52; a phone's stays 44 for the touch. */
  @media (pointer: fine) { .closed .btn { min-height: var(--control-h-sm); flex-shrink: 0; } }
  .closed span { display: inline-flex; align-items: center; gap: 6px; }
  /* What I wrote with my request: one line here, the whole of it on hover. */
  .closed .mine { display: block; max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
