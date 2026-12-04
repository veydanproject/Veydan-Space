<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The notes' list: a screen of its own on a phone; on a wide window the
  column beside the open note (core/ui/split, notes/entry/mobile `splitOf`).
-->
<script lang="ts">
  import { ask } from '$lib/core/ui/confirm.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import HubButton from '$lib/core/ui/HubButton.svelte';
  import NotesNav from '$lib/notes/mobile/NotesNav.svelte';
  import NoteRow from '$lib/notes/mobile/NoteRow.svelte';
  import BottomSheet from '$lib/core/mobile/BottomSheet.svelte';
  import ContextMenu, { type MenuEntry } from '$lib/core/ui/ContextMenu.svelte';
  import MoveFolderSheet from '$lib/notes/mobile/MoveFolderSheet.svelte';
  import { split } from '$lib/core/ui/split.svelte';
  import { notesMobileUi } from '$lib/notes/mobile/ui.svelte';
  import { newNoteHref } from '$lib/notes/mobile/nav';
  import { onNotesWritten } from '$lib/notes/mobile/api';
  import { emptyTrashClosing, reloadOnWrites } from '$lib/notes/mobile/beside';
  import {
    api,
    formatError,
    type NavChild,
    type NoteListFilter,
    type NoteListItem,
    type NoteNav,
  } from '$lib/notes/mobile/api';
  import { t, locale, type MobileKey } from '$lib/core/mobile/i18n';
  import { countKey } from '$lib/core/i18n';
  import type { RowAction, RowMode } from '$lib/notes/mobile/notes-editor';
  import { loadSort, saveSort, sortNotes, SORT_KEYS, type NoteSort } from '$lib/notes/sort';
  import { entitySummaryFor } from '$lib/notes/mobile/api';
  import NotesTable from '$lib/notes/components/NotesTable.svelte';
  import { noteScope, scopeColor, type ScopeSources } from '$lib/notes/list-scope';

  let notes = $state<NoteListItem[]>([]);
  // Until the first answer the list is unknown, not empty: «No notes yet» flashed for a frame
  // each time the list was opened again (the owner's iPhone, 2026-11-21).
  let loaded = $state(false);
  // The one row whose swipe buttons are shown.
  let revealedId = $state<string | null>(null);

  // Ordering shared with desktop (same localStorage key)
  let sort = $state<NoteSort>(loadSort());
  function setSort(next: NoteSort) {
    sort = next;
    saveSort(next);
  }
  const shown = $derived(sortNotes(notes, sort));
  const SORT_LABEL: Record<NoteSort['key'], MobileKey> = {
    updated_at: 'notes_sort_updated_at',
    created_at: 'notes_sort_created_at',
    title: 'notes_sort_title',
  };

  // List or table; a tablet starts in table mode
  const VIEW_KEY = 'notes-view-mode';
  const TABLET_MIN_PX = 768;
  function loadView(): 'list' | 'table' {
    const v = localStorage.getItem(VIEW_KEY);
    if (v === 'table' || v === 'list') return v;
    return window.innerWidth >= TABLET_MIN_PX ? 'table' : 'list';
  }
  let viewMode = $state<'list' | 'table'>(loadView());
  // A wide window's list is a column: the list, whatever the saved view, which is left as it is.
  const view = $derived(split.on ? 'list' : viewMode);
  function setViewMode(m: 'list' | 'table') {
    viewMode = m;
    try { localStorage.setItem(VIEW_KEY, m); } catch {}
  }
  let nav = $state<NoteNav | null>(null);

  // The scope line of a row names what the list of a computer names (list-scope.ts).
  const named = (list: { id: string; name: string; color: string }[] | undefined, id: string) => list?.find((x) => x.id === id);
  const sources = $derived<ScopeSources>({
    folderName: (id) => named(nav?.folders, id)?.name ?? id,
    folderColor: (id) => named(nav?.folders, id)?.color || undefined,
    workspaceName: (id) => named(nav?.all_workspaces, id)?.name ?? id,
    workspaceColor: (id) => named(nav?.all_workspaces, id)?.color || undefined,
    profileName: (id) => named(nav?.all_profiles, id)?.name ?? id,
  });
  function rowScope(n: NoteListItem): { scope?: { label: string; color?: string }; hide: { folder?: string; binding?: string } } {
    const s = noteScope(n.raw, sources);
    const color = scopeColor(s, sources);
    switch (s.kind) {
      case 'folder': {
        const name = sources.folderName!(s.id);
        return { scope: { label: s.more ? `${name} +${s.more}` : name, color }, hide: { folder: s.id } };
      }
      case 'workspace': return { scope: { label: sources.workspaceName!(s.id), color }, hide: { binding: s.binding } };
      case 'profile': return { scope: { label: sources.profileName!(s.id), color }, hide: { binding: s.binding } };
      default: return { hide: {} };
    }
  }
  let search = $state('');
  let searchOpen = $state(false);
  let menuOpen = $state(false);
  let error = $state('');
  let searchTimer: ReturnType<typeof setTimeout>;
  let busy = $state(false);

  // Filter lives in the URL so back navigation works. Beside an open note
  // (a wide window) the address is the note's: the list keeps the one it showed last.
  const listUrl = $derived(page.url.pathname === '/notes' ? page.url : new URL(notesMobileUi.listHref, page.url));
  $effect(() => {
    if (page.url.pathname === '/notes') notesMobileUi.listHref = page.url.pathname + page.url.search;
  });
  const filter = $derived<NoteListFilter>({
    kind: listUrl.searchParams.get('kind') || 'all',
    id: listUrl.searchParams.get('id') ?? undefined,
  });
  const rowMode = $derived<RowMode>(filter.kind === 'trash' ? 'trash' : filter.kind === 'archived' ? 'archived' : 'normal');
  const isMain = $derived(['all', 'pinned', 'archived'].includes(filter.kind));
  const folder = $derived<NavChild | undefined>(filter.kind === 'folder' ? nav?.folders.find((f) => f.id === filter.id) : undefined);
  // Sheets
  let sheet = $state<'none' | 'more' | 'quick' | 'move'>('none');
  let quickNote = $state<NoteListItem | null>(null);
  let moveTargets = $state<string[]>([]);

  // Multi-select
  let selecting = $state(false);
  let selected = $state<Set<string>>(new Set());

  // Pull to refresh
  let pull = $state(0);
  let refreshing = $state(false);
  let pullStartY = 0;
  let pulling = false;

  function title(): string {
    if (!nav) return $t('app_notes');
    const id = filter.id ?? '';
    switch (filter.kind) {
      case 'archived': return $t('notes_filter_archived');
      case 'trash': return $t('notes_filter_trash');
      case 'global': return $t('notes_filter_global');
      case 'workspace': return nav.workspaces.find((w) => w.id === id)?.name ?? $t('app_notes');
      case 'profile':
        for (const w of nav.workspaces) {
          const p = (w.profiles ?? []).find((x) => x.id === id);
          if (p) return p.name;
        }
        return $t('app_notes');
      case 'folder': return folder?.name ?? $t('app_notes');
      case 'smart': return nav.smart.find((s) => s.id === id)?.name ?? $t('app_notes');
      case 'domain':
      case 'tag': return id || $t('app_notes');
      default: return $t('app_notes');
    }
  }

  /** An empty list says why: a search or a filter found nothing, or the view itself is empty. */
  function emptyText(): string {
    if (search.trim()) return $t('common_nothing_found');
    switch (filter.kind) {
      case 'all': return $t('notes_list_empty');
      case 'trash': return $t('notes_list_empty_trash');
      case 'pinned': return $t('notes_list_empty_pinned');
      case 'archived': return $t('notes_list_empty_archived');
      default: return $t('common_nothing_found');
    }
  }

  function countLabel(n: number): string {
    return $t(countKey('panel_notes_count', n, $locale), { n: String(n) });
  }

  async function load() {
    try {
      [notes, nav] = await Promise.all([api.notes.list(search, filter), api.notes.nav()]);
    } catch (e) {
      error = formatError(e);
    } finally {
      loaded = true;
    }
  }

  // Reload whenever the URL filter changes.
  let seen = '';
  $effect(() => {
    const key = `${filter.kind}:${filter.id ?? ''}`;
    if (key === seen) return;
    seen = key;
    exitSelect();
    void load();
  });

  // A note edited beside the list (its title, its pin, a new one, a deleted one) shows in it.
  $effect(() => reloadOnWrites(onNotesWritten, load, () => busy));

  /** A note shown beside the list went (deleted from the list): the right part is emptied. */
  function closeShown(ids: string[]) {
    if (ids.some((id) => split.shows(`/notes/${id}`))) void goto(notesMobileUi.listHref, { replaceState: true });
  }

  function go(next: NoteListFilter) {
    const p = new URLSearchParams();
    if (next.kind !== 'all') p.set('kind', next.kind);
    if (next.id) p.set('id', next.id);
    const qs = p.toString();
    void goto(qs ? `/notes?${qs}` : '/notes');
  }

  function onSearch() {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(load, 200);
  }

  function closeSearch() {
    searchOpen = false;
    if (search) {
      search = '';
      void load();
    }
  }

  // ── Actions ──

  async function run(fn: () => Promise<unknown>) {
    busy = true;
    error = '';
    try {
      await fn();
      await load();
    } catch (e) {
      error = formatError(e);
    } finally {
      busy = false;
    }
  }

  function apply(action: RowAction, ids: string[]) {
    const one = async (id: string) => {
      switch (action) {
        case 'pin': {
          const n = notes.find((x) => x.id === id);
          return api.notes.update(id, { pinned: !n?.pinned });
        }
        case 'archive': return api.notes.update(id, { archived: true });
        case 'unarchive': return api.notes.update(id, { archived: false });
        case 'delete': return api.notes.delete(id);
        case 'restore': return api.notes.restore(id);
        case 'purge': return api.notes.purge(id);
      }
    };
    return run(async () => {
      for (const id of ids) await one(id);
      if (action === 'delete' || action === 'purge') closeShown(ids);
    });
  }

  async function onAction(action: RowAction, note: NoteListItem) {
    if (action === 'purge' && !(await ask({ title: $t('notes_purge_confirm', { title: note.title || $t('notes_untitled') }) }))) return;
    void apply(action, [note.id]);
  }

  function quickAct(action: RowAction) {
    const n = quickNote;
    sheet = 'none';
    if (n) onAction(action, n);
  }

  /** A long press and a swipe right alike (DS2-31): the note's sheet, «Выбрать» first; the reds under a line. */
  function openQuick(note: NoteListItem) {
    quickNote = note;
    sheet = 'quick';
  }

  const quickItems = $derived.by((): MenuEntry[] => {
    const n = quickNote;
    if (!n) return [];
    const choose: MenuEntry = { label: $t('notes_select'), icon: 'check-square', onselect: () => startSelect(n) };
    if (rowMode === 'trash') {
      return [
        choose,
        { label: $t('common_restore'), icon: 'rotate-ccw', onselect: () => quickAct('restore') },
        { type: 'separator' },
        { label: $t('notes_purge'), icon: 'trash-2', danger: true, onselect: () => quickAct('purge') },
      ];
    }
    return [
      choose,
      { label: n.pinned ? $t('notes_unpin') : $t('notes_pin'), icon: 'pin', onselect: () => quickAct('pin') },
      { label: $t('notes_move'), icon: 'folder', onselect: () => openMove([n.id]) },
      rowMode === 'archived'
        ? { label: $t('notes_unarchive'), icon: 'archive-restore', onselect: () => quickAct('unarchive') }
        : { label: $t('notes_archive'), icon: 'archive', onselect: () => quickAct('archive') },
      { type: 'separator' },
      { label: $t('notes_delete'), icon: 'trash-2', danger: true, onselect: () => quickAct('delete') },
    ];
  });

  function openMove(ids: string[]) {
    moveTargets = ids;
    sheet = 'move';
  }

  const moveCurrent = $derived.by((): string | null => {
    if (moveTargets.length !== 1) return null;
    const n = notes.find((x) => x.id === moveTargets[0]);
    return n?.chips.find((c) => c.kind === 'folder')?.id ?? null;
  });

  async function doMove(folderId: string | null) {
    const ids = moveTargets;
    sheet = 'none';
    await run(async () => {
      for (const id of ids) await api.notes.setFolder(id, folderId);
    });
    exitSelect();
  }

  async function emptyTrash() {
    if (!(await ask({ title: $t('notes_trash_empty_confirm') }))) return;
    await run(() => emptyTrashClosing(api.notes, closeShown));
  }

  // ── Multi-select ──

  function startSelect(note?: NoteListItem) {
    selecting = true;
    selected = new Set(note ? [note.id] : []);
  }
  function toggleSelect(note: NoteListItem) {
    const next = new Set(selected);
    if (next.has(note.id)) next.delete(note.id);
    else next.add(note.id);
    selected = next;
  }
  function exitSelect() {
    selecting = false;
    selected = new Set();
  }
  async function bulk(action: RowAction) {
    const ids = [...selected];
    if (!ids.length) return;
    if (action === 'purge' && !(await ask({ title: $t('notes_trash_empty_confirm') }))) return;
    await apply(action, ids);
    exitSelect();
  }

  // A touch anywhere but the open row closes it: another row, a long press, the empty list.
  // On the way up, so the touched row has seen that another one was open.
  function closeRevealed(e: TouchEvent) {
    if (!revealedId) return;
    const row = (e.target as HTMLElement | null)?.closest('[data-note-id]');
    if (row?.getAttribute('data-note-id') !== revealedId) revealedId = null;
  }

  // ── Pull to refresh ──

  function scroller(el: EventTarget | null): HTMLElement | null {
    return (el as HTMLElement | null)?.closest('.m-body') ?? null;
  }
  function onPullStart(e: TouchEvent) {
    const s = scroller(e.currentTarget);
    pulling = !!s && s.scrollTop <= 0 && !refreshing;
    pullStartY = e.touches[0].clientY;
  }
  function onPullMove(e: TouchEvent) {
    if (!pulling) return;
    const dy = e.touches[0].clientY - pullStartY;
    pull = dy > 0 ? Math.min(dy * 0.5, 80) : 0;
  }
  async function onPullEnd() {
    if (!pulling) return;
    pulling = false;
    if (pull < 60) {
      pull = 0;
      return;
    }
    pull = 48;
    refreshing = true;
    await load();
    refreshing = false;
    pull = 0;
  }

</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="m-page list" ontouchstart={(e) => { closeRevealed(e); onPullStart(e); }} ontouchmove={onPullMove} ontouchend={onPullEnd} ontouchcancel={onPullEnd}>
  <div class="pull" style:height="{pull}px">
    <span class:spin={refreshing}><Icon name="refresh-cw" size={18} /></span>
  </div>

  {#if selecting}
    <div class="m-header">
      <button class="m-ibtn" onclick={exitSelect} aria-label={$t('common_cancel')}><Icon name="x" size={22} /></button>
      <h1 class="m-title">{$t('notes_selected', { n: String(selected.size) })}</h1>
    </div>
  {:else}
    <div class="m-header">
      {#if isMain}
        <HubButton />
        <button class="m-ibtn" onclick={() => (menuOpen = true)} aria-label={$t('notes_nav_open')}><Icon name="menu" size={22} /></button>
      {:else}
        <a class="m-ibtn" href="/notes" aria-label={$t('common_back')}><Icon name="chevron-left" size={24} /></a>
      {/if}
      {#if folder}
        <span class="m-doc" style:--c={folder.color}><Icon name="folder" size={16} /></span>
      {/if}
      <h1 class="m-title">{title()}</h1>
      <button class="m-ibtn" class:on={searchOpen} onclick={() => (searchOpen = !searchOpen)} aria-label={$t('nav_search')}><Icon name="search" size={22} /></button>
      <button class="m-ibtn" onclick={() => (sheet = 'more')} aria-label={$t('nav_more')}><Icon name="more-vertical" size={22} /></button>
    </div>
    {#if searchOpen}
      <div class="m-search">
        <div class="field">
          <Icon name="search" size={16} />
          <input type="search" bind:value={search} oninput={onSearch} placeholder={$t('notes_search_placeholder')} {@attach (el: HTMLInputElement) => el.focus()} />
          {#if search}<button type="button" class="clear" onclick={() => { search = ''; load(); }} aria-label={$t('common_clear')}><Icon name="x" size={16} /></button>{/if}
        </div>
        <button type="button" class="cancel" onclick={closeSearch}>{$t('common_cancel')}</button>
      </div>
    {/if}
  {/if}

  {#if isMain && !selecting}
    <div class="m-seg">
      <button type="button" class="m-seg-btn" class:active={filter.kind === 'all'} onclick={() => go({ kind: 'all' })}>{$t('notes_all')}</button>
      <button type="button" class="m-seg-btn" class:active={filter.kind === 'pinned'} onclick={() => go({ kind: 'pinned' })}>{$t('notes_filter_pinned')}</button>
      <button type="button" class="m-seg-btn" class:active={filter.kind === 'archived'} onclick={() => go({ kind: 'archived' })}>{$t('notes_filter_archived')}</button>
    </div>
  {/if}

  <div class="m-body">
  {#if filter.kind === 'trash'}
    <p class="m-hint">{$t('notes_trash_hint')}</p>
    <!-- DS-STUB: the caption of the trash — no hint element in the design system; the phone's `.m-hint`. -->
    <p class="m-hint">{$t('notes_trash_server_note')}</p>
  {:else if !selecting && !isMain}
    <p class="m-sub count">{countLabel(notes.length)}</p>
  {/if}

  {#if error}
    <div class="err"><Notice tone="danger">{error}</Notice></div>
  {/if}

  {#if notes.length === 0 && !loaded}
    <!-- Not answered yet: nothing rather than «no notes». -->
  {:else if notes.length === 0}
    <!-- A search that found nothing: the one look of it (NotesList, ChatList), with the query. -->
    <div class="empty-state">
      {#if search.trim()}
        <div class="empty-icon"><Icon name="search" size={22} /></div>
        <p>{$t('common_nothing_found')}</p>
        <span>{$t('common_nothing_found_hint', { q: search.trim() })}</span>
      {:else}
        <div class="empty-icon"><Icon name={filter.kind === 'trash' ? 'trash-2' : 'notes'} size={22} /></div>
        <p>{emptyText()}</p>
      {/if}
    </div>
  {:else if notes.length && view === 'table' && !selecting}
    <div class="table-wrap">
      <NotesTable
        notes={shown.map((n) => n.raw)}
        allNotes={notes.map((n) => n.raw)}
        folders={nav?.folders ?? []}
        {sort}
        onsort={setSort}
        contextOf={entitySummaryFor}
        activeId={null}
        onselect={(id) => goto(`/notes/${id}`)}
        touch
      />
    </div>
  {:else if notes.length}
    <div class="rows divided">
      {#each shown as n (n.id)}
        {@const where = rowScope(n)}
        <NoteRow
          note={n}
          scope={where.scope}
          hide={where.hide}
          mode={rowMode}
          {selecting}
          selected={selected.has(n.id)}
          active={split.shows(`/notes/${n.id}`)}
          onopen={(x) => split.open(`/notes/${x.id}`)}
          ontoggle={toggleSelect}
          onlongpress={openQuick}
          onquick={openQuick}
          onaction={onAction}
          revealed={revealedId === n.id}
          otherRevealed={revealedId !== null && revealedId !== n.id}
          onreveal={(open) => { if (open) revealedId = n.id; else if (revealedId === n.id) revealedId = null; }}
        />
      {/each}
    </div>
  {/if}

  {#if filter.kind === 'trash' && notes.length}
    <button type="button" class="empty-trash" disabled={busy} onclick={emptyTrash}>
      {$t('notes_trash_empty_btn')}
    </button>
  {/if}
  </div>

  <!-- The only «new»: on a wide window it opens the note beside (core/ui/split). -->
  {#if !selecting && filter.kind !== 'trash'}
    <a class="m-fab" href={newNoteHref(listUrl)} onclick={split.follow} aria-label={$t('nav_new')}><Icon name="plus" size={22} /></a>
  {/if}
</div>

{#if selecting}
  <div class="bulk">
    {#if rowMode === 'trash'}
      <button type="button" onclick={() => bulk('restore')}><Icon name="rotate-ccw" size={20} /><span>{$t('common_restore')}</span></button>
      <button type="button" class="danger" onclick={() => bulk('purge')}><Icon name="trash-2" size={20} /><span>{$t('notes_purge')}</span></button>
    {:else}
      <button type="button" onclick={() => openMove([...selected])}><Icon name="folder" size={20} /><span>{$t('notes_move_btn')}</span></button>
      {#if rowMode === 'archived'}
        <button type="button" onclick={() => bulk('unarchive')}><Icon name="archive-restore" size={20} /><span>{$t('notes_unarchive')}</span></button>
      {:else}
        <button type="button" onclick={() => bulk('archive')}><Icon name="archive" size={20} /><span>{$t('notes_archive')}</span></button>
      {/if}
      <button type="button" class="danger" onclick={() => bulk('delete')}><Icon name="trash-2" size={20} /><span>{$t('notes_delete')}</span></button>
    {/if}
  </div>
{/if}

<NotesNav open={menuOpen} {nav} {filter} onclose={() => (menuOpen = false)} onselect={go} onchange={load} />

<BottomSheet open={sheet === 'more'} title={title()} onclose={() => (sheet = 'none')}>
  <div class="m-list">
    <button type="button" class="m-row" disabled={!notes.length} onclick={() => { sheet = 'none'; startSelect(); }}>
      <Icon name="check-square" size={20} /><span class="m-row-label">{$t('notes_select')}</span>
    </button>
  </div>
  {#if !split.on}
    <div class="group">{$t('notes_view')}</div>
    <div class="m-seg">
      <button type="button" class="m-seg-btn" class:active={viewMode === 'list'} onclick={() => setViewMode('list')}>{$t('notes_view_list')}</button>
      <button type="button" class="m-seg-btn" class:active={viewMode === 'table'} onclick={() => setViewMode('table')}>{$t('notes_view_table')}</button>
    </div>
  {/if}
  <div class="group">{$t('notes_sort')}</div>
  <div class="m-list">
    {#each SORT_KEYS as key (key)}
      <button type="button" class="m-row" onclick={() => setSort({ ...sort, key })}>
        <Icon name={key === 'title' ? 'type' : 'sort-descending'} size={20} />
        <span class="m-row-label">{$t(SORT_LABEL[key])}</span>
        {#if sort.key === key}<Icon name="check" size={18} />{/if}
      </button>
    {/each}
    <button type="button" class="m-row" onclick={() => setSort({ ...sort, asc: !sort.asc })}>
      <Icon name={sort.asc ? 'arrow-up' : 'arrow-down'} size={20} />
      <span class="m-row-label">{sort.asc ? $t('notes_sort_asc') : $t('notes_sort_desc')}</span>
    </button>
  </div>
</BottomSheet>

{#snippet quickHead()}<span class="menu-name">{quickNote?.title || $t('notes_untitled')}</span>{/snippet}
<ContextMenu open={sheet === 'quick' && !!quickNote} x={0} y={0} items={quickItems} header={quickHead} onclose={() => (sheet = 'none')} />

<MoveFolderSheet
  open={sheet === 'move'}
  folders={nav?.folders ?? []}
  current={moveCurrent}
  {busy}
  onclose={() => (sheet = 'none')}
  onmove={doMove}
/>

<style>
  .err { margin-bottom: var(--sp-3); }
  .list { min-height: 0; }
  .pull {
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    color: var(--text-3);
    transition: height var(--dur-fast);
  }
  .pull .spin { animation: spin 1s linear infinite; }
  .pull span { display: inline-flex; }
  .count { margin: 0 var(--sp-1) var(--sp-3); font-size: var(--fs-sm); }
  .group {
    padding: var(--sp-3) var(--sp-2) var(--sp-1);
    font-size: var(--fs-xs);
    font-weight: var(--fw-semibold);
    color: var(--text-2);
  }
  .table-wrap {
    margin: 0 calc(-1 * var(--sp-3));
    padding: 0 var(--sp-3);
    overflow-x: auto;
    -webkit-overflow-scrolling: touch;
  }
  .empty-trash {
    margin-top: auto;
    min-height: 48px;
    background: var(--m-card);
    border: 1px solid var(--m-card-border);
    border-radius: var(--radius-lg);
    box-shadow: var(--m-card-shadow);
    color: var(--danger-text);
    font-size: var(--fs-body);
    font-weight: var(--fw-semibold);
  }
  .rows { display: flex; flex-direction: column; gap: var(--sp-1); --rows-gap: var(--sp-1); padding-bottom: calc(52px + var(--fab-lift) + var(--sp-2)); }
  .menu-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .bulk {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 30;
    display: flex;
    background: var(--glass-bg);
    border-top: 1px solid var(--glass-border);
    box-shadow: var(--glass-highlight), var(--shadow-lg);
    -webkit-backdrop-filter: var(--glass-filter);
    backdrop-filter: var(--glass-filter);
    height: calc(var(--bar-plate-h) + var(--sab));
    padding-bottom: var(--sab);
  }
  /* Beside an open note the bar of the chosen rows stands in the list's column, not across the window. */
  :global(.shell.wide .split-list) .bulk { position: absolute; }
  .bulk button {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 3px;
    border: 0;
    border-radius: 0;
    background: transparent;
    color: var(--text);
    font-size: var(--fs-xs);
    font-weight: var(--fw-semibold);
  }
  .bulk button.danger { color: var(--danger-text); }
</style>
