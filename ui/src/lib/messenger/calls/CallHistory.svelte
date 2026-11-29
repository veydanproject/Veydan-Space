<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The journal of calls (the section «Звонки»), as a phone's journal: «Все» or
  «Пропущенные», under the headings of their days; the calls of one chat in
  a row of a day and of one kind are one row with their count. A missed
  call is red. The handset at the end of a row calls back the same way
  (a group: joins its call, or starts one); a press on the row opens the
  details (`onselect`), a right click or a long press its menu: call,
  video call, write, out of the journal. «Очистить историю» at the end.
-->
<script lang="ts">
  import { countKey, locale, localeTag, t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Skeleton from '$lib/core/ui/Skeleton.svelte';
  import ContextMenu, { type MenuEntry } from '$lib/core/ui/ContextMenu.svelte';
  import { toast } from '$lib/core/ui/toast.svelte';
  import Avatar from '../contacts/Avatar.svelte';
  import { chatStore } from '../chats/chatStore.svelte';
  import { nameStore } from '../groups/names.svelte';
  import { confirmStore } from '../shared/confirm.svelte';
  import { longpress } from '../shared/longpress';
  import { onPhone } from '../shared/phone';
  import { clock as timeOfDay, dayKey, dayLabel } from '../shared/time';
  import type { CallLogEntry, CallMedia } from '../api';
  import { callLog } from './callLog.svelte';
  import { dialable, dialer, targetOf, type DialTarget } from './dial.svelte';
  import { foldLog, isLogMissed, lineOf, logSections, type LogRow } from './log';
  import { callLineWords, duration, groupLineWords } from './words';

  interface Props {
    /** The row whose details are open (its `key`). */
    selected?: string | null;
    onselect: (row: LogRow) => void;
    /** «Написать»: the chat of the row. */
    onchat: (chatId: string) => void;
    /** «Позвонить» of an empty journal: a new call. */
    onnew?: () => void;
    /**
     * The column is its covers (72 px, a computer): an avatar per row, the
     * name its tooltip, the count of its calls on the corner (red: missed).
     */
    covers?: boolean;
  }
  let { selected = null, onselect, onchat, onnew, covers = false }: Props = $props();

  const phone = onPhone();
  const tr = (key: string, params?: Record<string, string>) => $t(key as 'msg_title', params);
  const howLong = (s: number) => duration(s, localeTag($locale));

  let filter = $state<'all' | 'missed'>('all');
  const entries = $derived(filter === 'missed' ? callLog.entries.filter(isLogMissed) : callLog.entries);
  const sections = $derived(logSections(foldLog(entries, dayKey), dayKey));

  const chatOf = (e: CallLogEntry) => chatStore.chats.find((c) => c.id === e.chat_id) ?? null;

  /** Who the row is with: the chat's title and picture, else what the names know of the key. */
  function who(e: CallLogEntry): { name: string; picture: string | null; seed: string } {
    const chat = chatOf(e);
    if (e.kind === 'group') return { name: chat?.title || $t('msg_gcall_line'), picture: chat?.picture ?? null, seed: e.chat_id };
    return { name: chat?.title || nameStore.label(e.peer), picture: chat?.picture ?? nameStore.picture(e.peer), seed: e.peer };
  }

  function glyph(e: CallLogEntry): string {
    if (e.kind === 'group') return e.media === 'video' ? 'video' : 'phone';
    if (isLogMissed(e)) return 'phone-x';
    return e.direction === 'in' ? 'phone-incoming' : 'phone-outgoing';
  }

  function words(e: CallLogEntry): string {
    const line = lineOf(e);
    if (e.kind === 'group') {
      const starter = e.direction === 'out' || !e.started_by ? null : nameStore.label(e.started_by);
      const people = (n: number) => $t(countKey('msg_gcall_people', n, $locale), { n: String(n) });
      const w = groupLineWords(line, tr, { live: false, starter, people, howLong });
      return w.detail ? `${w.title} · ${w.detail}` : w.title;
    }
    const w = callLineWords(line, tr, false, howLong);
    return w.detail ? `${w.title} · ${w.detail}` : w.title;
  }

  function heading(at: number): string {
    const l = dayLabel(at);
    return l.key ? $t(`msg_day_${l.key}` as 'msg_day_today') : l.text;
  }

  /** Whom a row calls back, when it can be called. */
  function target(e: CallLogEntry): DialTarget | null {
    const chat = chatOf(e);
    return dialable(chat) ? targetOf(chat) : null;
  }

  function back(e: CallLogEntry, media: CallMedia = e.media) {
    const to = target(e);
    if (to) dialer.call(to, media, phone);
  }

  let menu = $state<{ open: boolean; x: number; y: number; row: LogRow | null }>({ open: false, x: 0, y: 0, row: null });

  function forget(row: LogRow) {
    callLog.hide(row.calls.map((c) => c.call_id)).catch(() => toast.error($t('msg_calls_forget_failed'), { onAction: () => forget(row) }));
  }

  const items = $derived.by((): MenuEntry[] => {
    const row = menu.row;
    if (!row) return [];
    const e = row.head;
    const to = target(e);
    const calls: MenuEntry[] = !to ? []
      : e.kind === 'group'
        ? [{ label: $t('msg_calls_call'), icon: 'phone', onselect: () => back(e, 'audio') }]
        : [
            { label: $t('msg_calls_audio'), icon: 'phone', onselect: () => back(e, 'audio') },
            { label: $t('msg_calls_video'), icon: 'video', onselect: () => back(e, 'video') },
          ];
    return [
      ...calls,
      ...(chatOf(e) ? [{ label: $t('msg_calls_write'), icon: 'message-circle', onselect: () => onchat(e.chat_id) } as MenuEntry] : []),
      { type: 'separator' },
      { label: $t('msg_calls_forget'), icon: 'trash-2', danger: true, onselect: () => forget(row) },
    ];
  });

  async function clearAll() {
    if (!(await confirmStore.ask($t('msg_calls_clear_confirm'), $t('msg_calls_clear'), true, 'trash-2'))) return;
    callLog.clear().catch(() => toast.error($t('msg_calls_clear_failed'), { onAction: () => void clearAll() }));
  }

  /** The next page comes as the end of the list nears. */
  function nearEnd(e: Event) {
    const el = e.currentTarget as HTMLElement;
    if (el.scrollTop + el.clientHeight > el.scrollHeight - 200) callLog.more().catch(() => {});
  }
</script>

{#snippet row(r: LogRow)}
  {@const e = r.head}
  {@const p = who(e)}
  {@const to = target(e)}
  <li>
    <div class="list-row" class:active={selected === r.key} class:missed={r.missed}>
      <button class="list-row-main" onclick={() => onselect(r)} oncontextmenu={(ev) => { ev.preventDefault(); menu = { open: true, x: ev.clientX, y: ev.clientY, row: r }; }}
        use:longpress={{ onpress: (pt) => (menu = { open: true, x: pt.x, y: pt.y, row: r }) }}>
        <Avatar url={p.picture} label={p.name} seed={p.seed} size={48} />
        <span class="list-row-body">
          <span class="list-row-top">
            <span class="list-row-name">{p.name}</span>
            {#if r.calls.length > 1}<span class="count">({r.calls.length})</span>{/if}
            {#if e.kind === 'group'}<span class="list-row-mark"><Icon name="users" size={14} /></span>{/if}
            <span class="list-row-time">{timeOfDay(e.started_at)}</span>
          </span>
          <span class="list-row-bottom">
            <span class="glyph"><Icon name={glyph(e)} size={14} /></span>
            <span class="list-row-line what">{words(e)}</span>
          </span>
        </span>
      </button>
      <button class="dial" disabled={!to} onclick={() => back(e)} title={$t('msg_call_back')} aria-label={$t('msg_call_back')}>
        <Icon name={e.media === 'video' && e.kind === 'dm' ? 'video' : 'phone'} size={18} />
      </button>
    </div>
  </li>
{/snippet}

{#snippet cover(r: LogRow)}
  {@const p = who(r.head)}
  <li>
    <button class="list-cover" class:active={selected === r.key} title={p.name} aria-label={p.name} onclick={() => onselect(r)}
      oncontextmenu={(ev) => { ev.preventDefault(); menu = { open: true, x: ev.clientX, y: ev.clientY, row: r }; }}
      use:longpress={{ onpress: (pt) => (menu = { open: true, x: pt.x, y: pt.y, row: r }) }}>
      <Avatar url={p.picture} label={p.name} seed={p.seed} size={42} />
      {#if r.missed || r.calls.length > 1}<span class="list-cover-corner" class:muted={!r.missed} class:missed={r.missed}>{r.calls.length > 99 ? '99+' : r.calls.length}</span>{/if}
    </button>
  </li>
{/snippet}

{#if covers}
  <div class="covers" onscroll={nearEnd}>
    {#if !callLog.loaded}
      <span class="list-cover-empty" role="status"><span class="spinner" aria-hidden="true"></span></span>
    {:else if sections.length === 0}
      <span class="list-cover-empty" role="status" aria-label={callLog.failed ? $t('msg_calls_load_failed') : filter === 'missed' ? $t('msg_calls_empty_missed') : $t('msg_calls_empty')} title={callLog.failed ? $t('msg_calls_load_failed') : filter === 'missed' ? $t('msg_calls_empty_missed') : $t('msg_calls_empty')}><Icon name="phone" size={22} /></span>
    {:else}
      <ul class="covers-list">
        {#each sections as s (s.day)}{#each s.rows as r (r.key)}{@render cover(r)}{/each}{/each}
      </ul>
    {/if}
  </div>
{:else}
<div class="filter">
  <div class="tab-bar" role="tablist">
    <button role="tab" class="tab" class:active={filter === 'all'} aria-selected={filter === 'all'} onclick={() => (filter = 'all')}>{$t('msg_calls_all')}</button>
    <button role="tab" class="tab" class:active={filter === 'missed'} aria-selected={filter === 'missed'} onclick={() => (filter = 'missed')}>{$t('msg_calls_missed')}</button>
  </div>
</div>

<div class="list-wrap" onscroll={nearEnd}>
  {#if !callLog.loaded}
    <Skeleton height={64} size={48} trailing />
  {:else if callLog.failed && !callLog.entries.length}
    <div class="empty">
      <span class="empty-icon"><Icon name="alert-triangle" size={26} /></span>
      <p>{$t('msg_calls_load_failed')}</p>
      {#if callLog.reason}<span class="reason">{callLog.reason}</span>{/if}
      <button class="btn btn-ghost btn-sm" onclick={() => callLog.load()}><Icon name="arrow-forward-up" size={13} />{$t('common_try_again')}</button>
    </div>
  {:else if sections.length === 0}
    <div class="empty">
      <span class="empty-icon"><Icon name={filter === 'missed' ? 'phone-x' : 'phone'} size={26} /></span>
      <p>{filter === 'missed' ? $t('msg_calls_empty_missed') : $t('msg_calls_empty')}</p>
      {#if filter === 'all'}
        <span>{$t('msg_calls_empty_hint')}</span>
        {#if onnew}<button class="btn btn-primary btn-sm" onclick={onnew}><Icon name="phone" size={14} />{$t('msg_calls_call')}</button>{/if}
      {/if}
    </div>
  {:else}
    {#each sections as s (s.day)}
      <h3 class="day">{heading(s.at)}</h3>
      <ul class="list-rows">
        {#each s.rows as r (r.key)}{@render row(r)}{/each}
      </ul>
    {/each}
    {#if callLog.complete && filter === 'all'}
      <button class="clear" onclick={clearAll}><Icon name="trash-2" size={16} />{$t('msg_calls_clear')}</button>
    {/if}
  {/if}
</div>
{/if}

<ContextMenu bind:open={menu.open} x={menu.x} y={menu.y} {items} onclose={() => (menu.open = false)} />

<style>
  .filter { padding: 0 var(--sp-3) var(--sp-2); flex-shrink: 0; }
  /* The two sections at the left, 20 between them, the bar under the word (the .tab-bar of base.css). */
  .filter .tab-bar { display: flex; }
  /* On a phone the two sections are words on the screen's glow, the chosen one bold with a short mark (as every row of tabs). */
  :global(.msg-m) .filter { padding-inline: var(--sp-4); }
  :global(.msg-m) .filter .tab-bar { gap: var(--sp-5); padding: 0; border: 0; border-radius: 0; background: none; align-self: stretch; }
  :global(.msg-m) .filter .tab { position: relative; flex: 0 0 auto; min-height: var(--control-h-lg); padding: 0; border-radius: 0; background: none; font-size: var(--fs-base); }
  :global(.msg-m) .filter .tab.active { color: var(--text); font-weight: var(--fw-bold); background: none; }
  :global(.msg-m) .filter .tab.active::after { content: ''; position: absolute; left: 0; right: 0; bottom: var(--sp-1); height: 3px; border-radius: 3px; background: var(--accent); }
  :global(.msg-m) .list-wrap { -webkit-mask-image: linear-gradient(to bottom, transparent, black var(--sp-5)); mask-image: linear-gradient(to bottom, transparent, black var(--sp-5)); }
  .list-wrap { flex: 1; min-height: 0; overflow-y: auto; padding: 0 var(--sp-2) var(--sp-2); }
  .day { margin: var(--sp-3) var(--sp-3) var(--sp-1); font-size: var(--fs-xs); font-weight: var(--fw-semibold); color: var(--text-3); }
  .day:first-child { margin-top: var(--sp-1); }
  /* The rows are the .list-row of base.css, as the chats: 64, an avatar of 48, a hairline between two rows;
     the row's main part a .list-row-main button, the handset at its end. */
  .dial:focus-visible, .clear:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: -2px; }
  .missed .list-row-name, .missed .count { color: var(--danger-text); }
  .count { font-size: var(--fs-sm); color: var(--text-2); flex-shrink: 0; }
  .glyph { display: inline-flex; color: var(--text-3); flex-shrink: 0; }
  .missed .glyph { color: var(--danger-text); }
  .what { font-variant-numeric: tabular-nums; }
  .dial {
    flex-shrink: 0; width: 36px; height: 36px; margin: 0 calc(var(--sp-1) * -1) 0 var(--sp-2); border: none; border-radius: var(--radius);
    display: inline-flex; align-items: center; justify-content: center; background: none; color: var(--success-text); cursor: pointer;
  }
  @media (hover: hover) { .dial:hover:not(:disabled) { background: var(--success-bg); } }
  .dial:disabled { color: var(--text-3); opacity: 0.45; cursor: default; }
  .empty { display: flex; flex-direction: column; align-items: center; gap: var(--sp-2); text-align: center; padding: var(--sp-8) var(--sp-4); color: var(--text-3); }
  .empty p { margin: 0; color: var(--text-body); font-weight: var(--fw-semibold); font-size: var(--fs-sm); }
  .empty > span:not(.empty-icon) { font-size: var(--fs-xs); line-height: var(--lh-base); max-width: 260px; }
  .reason { font-family: var(--font-mono); font-size: var(--fs-xs) !important; color: var(--text-3); overflow-wrap: anywhere; }
  .empty-icon { width: 56px; height: 56px; border-radius: 50%; display: inline-flex; align-items: center; justify-content: center; background: var(--accent-tint); color: var(--accent-text-2); margin-bottom: var(--sp-1); }
  .empty .btn { margin-top: var(--sp-2); }
  .clear {
    display: flex; align-items: center; justify-content: center; gap: var(--sp-1); width: fit-content; height: 36px; margin: var(--sp-2) auto 0;
    padding: 0 var(--sp-3); border: none; border-radius: var(--radius); background: none; cursor: pointer; color: var(--text-3); font: inherit; font-size: var(--fs-sm);
  }
  .clear:hover { color: var(--danger-text); }
  /* The column of covers: the open one lit, the count on the corner. */
  .covers { flex: 1; min-height: 0; overflow-y: auto; scrollbar-width: none; display: flex; flex-direction: column; align-items: center; padding: var(--sp-1) 0 var(--sp-3); }
  .covers-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; align-items: center; gap: var(--sp-1); }
  @media (pointer: coarse) { .dial { width: 44px; height: 44px; } }
</style>
