<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import type { NoteListItem } from '$lib/notes/types';
  import Icon from '$lib/core/Icon.svelte';
  import ChipMark from '$lib/core/ui/ChipMark.svelte';
  import { t } from '$lib/core/i18n';
  import { isEntityKind, parseBinding } from '$lib/core/bindings';
  import { entitySummary } from '$lib/notes/context';
  import { noteScope, scopeColor as colorOfScope } from '$lib/notes/list-scope';
  import { relativeTime } from '$lib/notes/relative-time';

  interface Props {
    notes: NoteListItem[];
    activeId: string | null;
    onselect: (id: string) => void;
    /** Offered by the empty state; left out where an empty list is a filter's or a search's result. */
    oncreate?: () => void;
    /** What an empty list says; "No notes yet." by default. */
    emptyText?: string;
    /** The search the list is the result of: an empty one says «Nothing found» with it. */
    search?: string;
    workspaceName?: (id: string) => string;
    workspaceColor?: (id: string) => string | undefined;
    profileName?: (id: string) => string;
    folderName?: (id: string) => string;
    folderColor?: (id: string) => string | undefined;
  }

  let { notes, activeId, onselect, oncreate, emptyText, search, workspaceName, workspaceColor, profileName, folderName, folderColor }: Props = $props();

  const sources = $derived({ workspaceName, workspaceColor, profileName, folderName, folderColor });

  // Folders first — original context
  function scopeLabel(n: NoteListItem): string {
    const scope = noteScope(n, sources);
    switch (scope.kind) {
      case 'folder': {
        const name = folderName?.(scope.id) ?? scope.id;
        return scope.more ? `${name} +${scope.more}` : name;
      }
      case 'workspace': return workspaceName?.(scope.id) ?? scope.id;
      case 'profile': return profileName?.(scope.id) ?? scope.id;
      default: return $t('notes_scope_global');
    }
  }

  /** What the scope line already names (see scopeLabel), so the chips do not repeat it. */
  function scopeShown(n: NoteListItem): { folder?: string; binding?: string } {
    const scope = noteScope(n, sources);
    if (scope.kind === 'folder') return { folder: scope.id };
    if (scope.kind === 'workspace' || scope.kind === 'profile') return { binding: scope.binding };
    return {};
  }

  /**
   * Folders, entities, domain, tags. A folder and a tag take the user's colour;
   * an entity and a domain none (neutral): the kind is told by the mark.
   */
  function cardChips(n: NoteListItem) {
    const chips: { kind: string; label: string; color?: string }[] = [];
    const shown = scopeShown(n);
    for (const fid of n.folder_ids) {
      if (fid === shown.folder) continue;
      const label = folderName?.(fid) ?? fid;
      chips.push({ kind: 'folder', label, color: folderColor?.(fid) || undefined });
    }
    for (const b of n.bindings) {
      if (b === shown.binding) continue;
      const parsed = parseBinding(b);
      if (!parsed) continue;
      if (isEntityKind(parsed.kind)) {
        const entity = entitySummary(parsed.kind, parsed.value);
        // A workspace keeps its own colour; any other entity is neutral.
        if (entity) chips.push({ kind: parsed.kind, label: entity.name, color: entity.color || undefined });
      } else if (parsed.kind === 'domain') {
        chips.push({ kind: 'domain', label: parsed.value });
      }
    }
    for (const t of n.tags) chips.push({ kind: 'tag', label: t.name, color: t.color || undefined });
    return chips;
  }

  function scopeColor(n: NoteListItem): string | undefined {
    return colorOfScope(noteScope(n, sources), sources);
  }

  const relative = (iso: string) => relativeTime(iso, $t);
</script>

<div class="notes-list divided">
  {#if notes.length === 0}
    <div class="empty-state">
      {#if search?.trim()}
        <span class="empty-icon"><Icon name="search" size={22} /></span>
        <p>{$t('common_nothing_found')}</p>
        <span>{$t('common_nothing_found_hint', { q: search.trim() })}</span>
      {:else}
        <span class="empty-icon"><Icon name="file-text" size={22} /></span>
        <p>{emptyText ?? $t('notes_list_empty')}</p>
      {/if}
      {#if oncreate}
        <button class="btn btn-primary btn-sm" onclick={oncreate}>
          <Icon name="plus" size={13} /> {$t('notes_list_new')}
        </button>
      {/if}
    </div>
  {:else}
    {#each notes as note (note.id)}
      <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
      <div
        class="note-card"
        class:active={note.id === activeId}
        onclick={() => onselect(note.id)}
        role="button"
        tabindex="0"
        onkeydown={(e) => e.key === 'Enter' && onselect(note.id)}
      >
        <div class="card-top">
          <span class="note-title">
            {#if note.pinned}
              <Icon name="pin" size={11} />
            {/if}
            {note.title || $t('notes_untitled')}
          </span>
          <span class="note-meta">
            {#if note.has_draft}
              <span class="draft-dot" title={$t('notes_unsaved_draft')}></span>
            {/if}
            <span class="note-format">{note.format}</span>
          </span>
        </div>

        <div class="card-mid">
          <span class="scope-badge tinted-text" style:--chip={scopeColor(note)}>
            {scopeLabel(note)}
          </span>
          <span class="note-time">{relative(note.updated_at)}</span>
        </div>

        {#if note.snippet}
          <p class="note-preview note-snippet">{@html note.snippet}</p>
        {:else if note.preview}
          <p class="note-preview">{note.preview}</p>
        {/if}

        {#if cardChips(note).length > 0}
          {@const shown = cardChips(note).slice(-3)}
          {@const last = shown[shown.length - 1]}
          <div class="card-tags">
            {#each shown.slice(0, -1) as chip, i (i)}
              <span class="tag-chip tinted" style:--chip={chip.color}><ChipMark kind={chip.kind} />{chip.label}</span>
            {/each}
            <!-- The last chip and +N go together: +N never wraps onto a line of its own. -->
            <span class="tag-tail">
              <span class="tag-chip tinted" style:--chip={last.color}><ChipMark kind={last.kind} />{last.label}</span>
              {#if cardChips(note).length > 3}
                <span class="tag-chip tag-more">+{cardChips(note).length - 3}</span>
              {/if}
            </span>
          </div>
        {/if}
      </div>
    {/each}
  {/if}
</div>

<style>
  .notes-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
    --rows-gap: 10px;
  }

  .note-card {
    background: transparent;
    border: 1px solid transparent;
    border-radius: var(--radius-lg);
    padding: var(--sp-4);
    cursor: pointer;
    transition: border-color 0.15s, background 0.15s, box-shadow 0.15s;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .note-card:hover { background: var(--surface-hover); }
  /* Active card per design: raised surface + accent ring + soft glow */
  .note-card.active {
    border-color: var(--accent-border);
    background: var(--accent-bg);
    box-shadow: none;
  }

  .card-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.4rem;
  }

  .note-title {
    font-size: var(--fs-body);
    font-weight: var(--fw-semibold);
    color: var(--text);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    display: flex;
    align-items: center;
    gap: 0.3rem;
    flex: 1;
    min-width: 0;
  }

  .note-meta {
    display: flex;
    align-items: center;
    gap: 0.3rem;
    flex-shrink: 0;
  }

  .note-format {
    font-size: var(--fs-xs);
    font-weight: var(--fw-semibold);
    color: var(--text-faint);
    font-family: var(--font-mono);
    background: var(--border);
    padding: 2px 6px;
    border-radius: var(--radius-badge);
  }

  .draft-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--warn-text);
    flex-shrink: 0;
  }

  .card-mid {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.4rem;
  }

  .scope-badge {
    font-size: var(--fs-xs);
    font-weight: var(--fw-medium);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    max-width: 140px;
  }
  /* A profile or nothing: no colour of the user's, the neutral text. */
  .scope-badge:not([style*='--chip']) { color: var(--text-2); }

  .note-time {
    font-size: var(--fs-xs);
    color: var(--text-3);
    flex-shrink: 0;
  }

  .note-preview {
    margin: 0;
    font-size: var(--fs-xs);
    color: var(--text-2);
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    line-height: var(--lh-snug);
  }

  .note-snippet :global(mark) {
    background: color-mix(in srgb, var(--accent) 25%, transparent);
    color: var(--text);
    border-radius: 2px;
    padding: 0 1px;
  }

  .card-tags {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-1);
  }

  .tag-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--fs-xs);
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    border-width: 1px;
    border-style: solid;
    font-weight: var(--fw-semibold);
    white-space: nowrap;
  }

  .tag-tail { display: inline-flex; gap: var(--sp-1); min-width: 0; }
  /* +N is a chip of the tags' height, on the quiet surface */
  .tag-more { background: var(--surface-2); border-color: var(--border); color: var(--text-2); }
</style>
