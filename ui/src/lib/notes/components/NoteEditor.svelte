<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import Notice from '$lib/core/ui/Notice.svelte';
  import { registerBusy, typedRecently } from '$lib/core/ui/busy';
  import { matches } from '$lib/core/keybindings';
  import { notesStore } from '$lib/notes/store/notes.svelte';
  import { directory } from '$lib/core/directory';
  import { syncStore } from '$lib/core/store/sync.svelte';
  import { api, DEFAULT_ATTACHMENT_POLICY, type AttachmentTransfer } from '$lib/notes/api';
  import { onAttachmentTransfer, pickNativeFiles } from '$lib/notes/attachmentTransfer';
  import type { NoteTag, NoteFolder, Note, NoteAttachment } from '$lib/notes/types';
  import Icon from '$lib/core/Icon.svelte';
  import NoteTagsInput from './NoteTagsInput.svelte';
  import NoteHistoryPanel from './NoteHistoryPanel.svelte';
  import NoteHistoryMerge from './NoteHistoryMerge.svelte';
  import NoteToolbar, { type EditorMode } from './NoteToolbar.svelte';
  import NoteRichEditor from './NoteRichEditor.svelte';
  import NoteFindBar from './NoteFindBar.svelte';
  import { stripAttachmentLinks } from '$lib/notes/attachmentLinks';
  import NoteAttachments from './NoteAttachments.svelte';
  import NoteLinks from './NoteLinks.svelte';
  import NoteContext from './NoteContext.svelte';
  import { isEntityBinding, isEntityKind, parseBinding } from '$lib/core/bindings';
  import { canBindEntities, contextKeys, ensureEntitiesLoaded, entitySummary, resolvePlaceholder } from '$lib/notes/context';
  import Dialog from '$lib/core/ui/Dialog.svelte';
  import { ask } from '$lib/core/ui/confirm.svelte';
  import CaptureScreen from '$lib/notes/media/CaptureScreen.svelte';
  import MediaPrefsBar from '$lib/notes/media/MediaPrefsBar.svelte';
  import { loadPrefs, savePrefs } from '$lib/notes/media/prefs';
  import { mediaT } from '$lib/notes/media/strings';
  import type { CaptureFile, MediaKind, MediaPrefs } from '$lib/notes/media/types';
  import WikiLinkPicker from './WikiLinkPicker.svelte';
  import { extractWikiTargets, unclosedMarkAt, wikiMarkup, TPL_CLOSE, TPL_OPEN, WIKI_CLOSE, WIKI_OPEN } from '$lib/notes/tiptap-ext';
  import { placeholderMarkup } from '$lib/notes/templates';
  import { templateNotes } from '$lib/notes/filter';
  import PlaceholderPicker from './PlaceholderPicker.svelte';
  import { applyAction, shiftIndent, continueList, type EditAction, type EditResult } from '$lib/notes/markdown-edit';
  import { attachmentHref, markdownDestination, wordCount } from '$lib/notes/markdown';
  import { pasteHasHiddenFiles } from '$lib/notes/files';
  import { t, locale } from '$lib/core/i18n';
  import { relTime, formatError, formatBytes, hasErrorCode } from '$lib/core/utils';
  import { onMount, tick, untrack } from 'svelte';
  import { textareaCaret } from '$lib/core/ui/caret';

  interface Props {
    allTags: NoteTag[];
    folders: NoteFolder[];
  }

  let { allTags, folders }: Props = $props();

  const note = $derived(notesStore.activeNote);

  // A card of an entity that keeps the link on its side (a password tagged
  // `note:id`) stays only while that entity still refers to this note.
  $effect(() => {
    const current = note;
    if (!current) return;
    const stale = current.bindings.filter((b) => {
      const parsed = parseBinding(b);
      if (!parsed?.value) return false;
      const def = directory.get(parsed.kind);
      if (!def?.link || !def.referring) return false;
      const exists = def.list().some((e) => e.id === parsed.value);
      return exists && !def.referring(`note:${current.id}`).includes(parsed.value);
    });
    for (const binding of stale) void notesStore.removeNoteBinding(current.id, binding);
  });

  /** Links an owner keeps on its side (passwords) go through it; other bindings go straight onto the note. */
  function bindEntity(noteId: string, binding: string): Promise<void> {
    const parsed = parseBinding(binding);
    const def = parsed?.value ? directory.get(parsed.kind) : undefined;
    if (parsed && def?.link) return def.link.add(parsed.value, `note:${noteId}`);
    return notesStore.addNoteBinding(noteId, binding);
  }
  const saveStatus = $derived(notesStore.saveStatus);
  const externalChange = $derived(notesStore.externalChange);

  let titleValue = $state('');
  let contentValue = $state('');
  let titleInputEl: HTMLInputElement | null = $state(null);

  // The editor takes the title and body of the note when another note opens or the store puts
  // a new body in (`contentRev`); a save answer, a title, tags or a pin leave what is typed.
  const bodyKey = $derived(note ? `${note.id}:${notesStore.contentRev}` : null);
  $effect(() => {
    if (!bodyKey) return;
    untrack(() => {
      if (!note) return;
      titleValue = note.title;
      contentValue = note.content ?? '';
    });
  });

  let textareaEl: HTMLTextAreaElement | null = $state(null);
  let titleHovered = $state(false);
  let showHistory = $state(false);
  let mergeHistoryId = $state<string | null>(null);
  let showSyncConflict = $state(false);
  let syncLocalDevice = $state('');
  let syncRemoteDevice = $state('');
  // Token of the loaded conflict snapshot; bumping the key reloads a stale one.
  let syncConflictToken = '';
  let syncConflictKey = $state(0);
  const syncConflict = $derived(!!note && (syncStore.status?.conflicts ?? []).some((c) => c.note_id === note.id));

  // ── Editing modes: `rich` (WYSIWYG, default) and `source` (raw Markdown) ─────
  const MODE_KEY = 'notes-editor-mode';
  function loadMode(): EditorMode {
    try {
      // 'edit' is the pre-WYSIWYG name of the source mode
      const v = localStorage.getItem(MODE_KEY);
      if (v === 'source' || v === 'edit') return 'source';
    } catch {}
    return 'rich';
  }
  let mode = $state<EditorMode>(loadMode());
  let findOpen = $state(false);
  let findBar: NoteFindBar | null = $state(null);
  let richEditor: NoteRichEditor | null = $state(null);

  function setMode(m: EditorMode) {
    mode = m;
    try { localStorage.setItem(MODE_KEY, m); } catch {}
  }

  // Read-only in the trash, and while the next note loads: what is typed into the one still
  // on screen would belong to neither.
  const readonly = $derived((note?.deleted ?? false) || notesStore.noteLoading);
  const stats = $derived({ words: wordCount(contentValue), chars: contentValue.length });

  function setContent(content: string) {
    contentValue = content;
    notesStore.onContentChange(content);
  }

  /** Apply a text transformation to the source textarea, restore selection, and schedule autosave. */
  function applyEdit(r: EditResult) {
    setContent(r.text);
    tick().then(() => {
      if (!textareaEl) return;
      textareaEl.focus();
      textareaEl.setSelectionRange(r.selStart, r.selEnd);
    });
  }

  function runAction(action: EditAction) {
    if (readonly) return;
    if (mode === 'rich') { richEditor?.runAction(action); return; }
    const start = textareaEl?.selectionStart ?? contentValue.length;
    const end = textareaEl?.selectionEnd ?? contentValue.length;
    applyEdit(applyAction(contentValue, start, end, action));
  }

  /** Find/replace works on the source textarea, so it switches the mode. */
  function openFind() {
    setMode('source');
    findOpen = true;
    tick().then(() => findBar?.focus());
  }

  /** Editor shortcuts from the shared map (physical key, any layout). */
  function onRichHotkey(e: KeyboardEvent): boolean {
    if (matches(e, 'editor.link')) { runAction('link'); return true; }
    if (matches(e, 'editor.find')) { openFind(); return true; }
    if (matches(e, 'editor.save')) { void notesStore.save(); return true; }
    if (matches(e, 'editor.bold')) { runAction('bold'); return true; }
    if (matches(e, 'editor.italic')) { runAction('italic'); return true; }
    return false;
  }

  function onEditorKeydown(e: KeyboardEvent) {
    const ta = e.currentTarget as HTMLTextAreaElement;
    const { selectionStart: s, selectionEnd: en } = ta;
    const mod = e.ctrlKey || e.metaKey;

    if (wikiOpen) {
      if (e.key === 'Escape') { wikiOpen = false; return; }
      if (wikiPicker?.handleKeydown(e)) return;
    }
    if (tplOpen) {
      if (e.key === 'Escape') { tplOpen = false; return; }
      if (tplPicker?.handleKeydown(e)) return;
    }
    if (matches(e, 'editor.bold')) { e.preventDefault(); runAction('bold'); return; }
    if (matches(e, 'editor.italic')) { e.preventDefault(); runAction('italic'); return; }
    if (matches(e, 'editor.link')) { e.preventDefault(); runAction('link'); return; }
    if (matches(e, 'editor.find')) { e.preventDefault(); openFind(); return; }
    if (matches(e, 'editor.save')) { e.preventDefault(); void notesStore.save(); return; }
    if (readonly) return;
    // Shift+Tab may arrive with a different `key` on WebKitGTK; `code` is stable
    if (e.key === 'Tab' || e.code === 'Tab') {
      e.preventDefault();
      applyEdit(shiftIndent(contentValue, s, en, e.shiftKey));
      return;
    }
    if (e.key === 'Enter' && !e.shiftKey && !mod && s === en) {
      const r = continueList(contentValue, s);
      if (r) { e.preventDefault(); applyEdit(r); }
    }
  }

  // ── Wiki links: `[[` autocomplete in source mode, navigation, backlinks panel ─
  let wikiOpen = $state(false);
  let wikiQuery = $state('');
  let wikiIndex = $state(0);
  let wikiStart = 0;
  let wikiPicker: WikiLinkPicker | null = $state(null);
  let linksOpen = $state(false);
  let linksVersion = $state(0);

  /** Track an unclosed `[[` immediately before the caret. */
  function updateWikiState() {
    const pos = textareaEl?.selectionStart ?? contentValue.length;
    const before = contentValue.slice(0, pos);
    const open = unclosedMarkAt(before, WIKI_OPEN, WIKI_CLOSE);
    if (open < 0) {
      wikiOpen = false;
      return;
    }
    wikiStart = open;
    wikiQuery = before.slice(open + WIKI_OPEN.length);
    wikiIndex = 0;
    wikiOpen = true;
  }

  // ── Template placeholders: `{{` autocomplete in source mode ─────────────────
  let tplOpen = $state(false);
  let tplQuery = $state('');
  let tplIndex = $state(0);
  let tplStart = 0;
  let tplPicker: PlaceholderPicker | null = $state(null);

  /** Track an unclosed `{{` immediately before the caret. */
  function updateTplState() {
    const pos = textareaEl?.selectionStart ?? contentValue.length;
    const before = contentValue.slice(0, pos);
    const open = unclosedMarkAt(before, TPL_OPEN, TPL_CLOSE);
    if (open < 0) { tplOpen = false; return; }
    tplStart = open;
    tplQuery = before.slice(open + TPL_OPEN.length);
    tplIndex = 0;
    tplOpen = true;
  }

  /** Notes in the Templates folder keep `{{name}}`; everywhere else the value is expanded at once. */
  const isTemplateNote = $derived(!!note && templateNotes(notesStore.list, folders).some((n) => n.id === note.id));
  const previewPlaceholder = (name: string) => resolvePlaceholder(name, titleValue, note?.bindings ?? []);
  function placeholderText(name: string): string {
    if (isTemplateNote) return placeholderMarkup(name);
    return previewPlaceholder(name) || placeholderMarkup(name);
  }

  /** Replace the partial `{{query` with the placeholder markup or its value. */
  function pickPlaceholder(name: string) {
    const pos = textareaEl?.selectionStart ?? contentValue.length;
    const markup = placeholderText(name);
    const rest = contentValue.slice(pos);
    const skip = rest.startsWith(TPL_CLOSE) ? TPL_CLOSE.length : 0;
    const text = contentValue.slice(0, tplStart) + markup + rest.slice(skip);
    tplOpen = false;
    const caret = tplStart + markup.length;
    applyEdit({ text, selStart: caret, selEnd: caret });
  }

  /** Replace the partial `[[query` with a completed link. */
  function pickWikiLink(target: string, label?: string | null) {
    const pos = textareaEl?.selectionStart ?? contentValue.length;
    const link = wikiMarkup(target, label);
    const rest = contentValue.slice(pos);
    const skip = rest.startsWith(WIKI_CLOSE) ? WIKI_CLOSE.length : 0;
    const text = contentValue.slice(0, wikiStart) + link + rest.slice(skip);
    wikiOpen = false;
    const caret = wikiStart + link.length;
    applyEdit({ text, selStart: caret, selEnd: caret });
  }

  // ── Context: entity bindings and `[[kind:id]]` mentions as cards ─────────────
  const CONTEXT_KEY = 'notes-context-open';
  let contextOpen = $state(localStorage.getItem(CONTEXT_KEY) !== '0');
  let contextFocus = $state<string | null>(null);
  const mentions = $derived(extractWikiTargets(contentValue).filter(isEntityBinding));
  const contextCount = $derived(contextKeys(note?.bindings ?? [], mentions, note?.id).length);
  /** The Context toggle is offered where the panel can have content: bound objects, or kinds to bind. */
  const showContext = $derived(contextCount > 0 || canBindEntities());

  function toggleContext() {
    contextOpen = !contextOpen;
    try { localStorage.setItem(CONTEXT_KEY, contextOpen ? '1' : '0'); } catch {}
  }

  /** Start a wiki link at the caret; opens the picker via the editors' `[[` tracking. */
  function startWikiLink() {
    if (readonly) return;
    if (mode === 'rich') { richEditor?.insertText(WIKI_OPEN); return; }
    const pos = textareaEl?.selectionStart ?? contentValue.length;
    const text = contentValue.slice(0, pos) + WIKI_OPEN + contentValue.slice(pos);
    applyEdit({ text, selStart: pos + WIKI_OPEN.length, selEnd: pos + WIKI_OPEN.length });
    tick().then(updateWikiState);
  }

  // `insertLink` request from the command palette
  $effect(() => {
    if (notesStore.uiRequest?.kind !== 'insertLink') return;
    notesStore.uiRequest = null;
    startWikiLink();
  });

  /** Open a linked note by id or title; create it when nothing matches. Entity mentions open their card. */
  async function openWikiLink(target: string) {
    if (isEntityBinding(target)) {
      contextOpen = true;
      contextFocus = target;
      return;
    }
    const key = target.trim().toLowerCase();
    const find = () =>
      notesStore.list.find((n) => n.id === target) ?? notesStore.list.find((n) => n.title.toLowerCase() === key);
    let hit = find();
    if (!hit) {
      // The list may lag behind a rename; reload before deciding to create
      await notesStore.refresh();
      hit = find();
    }
    if (hit) { await notesStore.openNote(hit.id); return; }
    if (readonly || !target.trim()) return;
    const created = await notesStore.createNote({ title: target.trim(), bindings: note?.bindings ?? [] });
    await notesStore.openNote(created.id);
  }

  $effect(() => {
    if (saveStatus !== 'saved') return;
    // untrack: reading linksVersion here would make the effect depend on itself
    untrack(() => linksVersion++);
  });

  // ── Attachments: paste, OS drag-and-drop, panel ──────────────────────────────
  let attachments = $state<NoteAttachment[]>([]);
  let attachmentsOpen = $state(false);
  /** Large uploads/downloads in flight, keyed by `note_id/name`. */
  let transfers = $state<Map<string, AttachmentTransfer>>(new Map());
  let attachError = $state<string | null>(null);
  /** Vault-only attachments at or above this size ask before downloading. */
  let askAboveBytes = $state(DEFAULT_ATTACHMENT_POLICY.ask_above_mib * 1024 * 1024);
  /** Note whose download prompt the user dismissed. */
  let fetchDismissed = $state<string | null>(null);
  const pendingFetch = $derived(attachments.filter((a) => !a.present && a.size >= askAboveBytes));
  const pendingFetchBytes = $derived(pendingFetch.reduce((n, a) => n + a.size, 0));

  /** The attachment names of the note as last read, for «File deleted» in the text. */
  let attachmentNames = $state<{ noteId: string; names: Set<string> } | null>(null);
  const knownAttachments = $derived(
    note && attachmentNames?.noteId === note.id ? { prefix: `attachments/${note.id}/`, names: attachmentNames.names } : null,
  );

  async function loadAttachments() {
    const forId = note?.id;
    attachments = forId ? await api.notes.attachmentList(forId) : [];
    if (forId) attachmentNames = { noteId: forId, names: new Set(attachments.map((a) => a.name)) };
  }

  $effect(() => {
    if (note?.id) void loadAttachments();
  });

  /**
   * Deletes an attachment by hand. Its links go out of the text first, saved through the normal
   * path: a link left in the text would bring the file back from another device (the sync of
   * notes lets a link win over a deletion). A failed save keeps the text and the file as they were.
   */
  async function removeAttachment(a: NoteAttachment) {
    if (!note) return;
    const id = note.id;
    attachError = null;
    const before = contentValue;
    const stripped = stripAttachmentLinks(before, id, a.name);
    if (stripped !== before) {
      setContent(stripped);
      await notesStore.save();
      if (notesStore.saveStatus === 'failed' || notesStore.saveStatus === 'external') {
        attachError = $t(notesStore.saveStatus === 'failed' ? 'note_status_error' : 'note_status_external');
        if (note?.id === id) setContent(before);
        return;
      }
    }
    try {
      await api.notes.attachmentDelete(id, a.name);
    } catch (e) {
      attachError = formatError(e);
    }
    await loadAttachments();
  }

  /** Download a vault-only attachment into the note's directory. */
  async function fetchAttachment(a: NoteAttachment) {
    if (!note) return;
    attachError = null;
    try {
      await api.notes.attachmentFetch(note.id, a.name);
    } catch (e) {
      attachError = formatError(e);
      attachmentsOpen = true;
    }
    await loadAttachments();
  }

  async function fetchPending() {
    const id = note?.id;
    for (const a of pendingFetch) {
      if (note?.id !== id) return;
      await fetchAttachment(a);
    }
  }

  /** Keeps a file the device waits to remove; the list reloads and the line goes. */
  async function keepAttachment(a: NoteAttachment) {
    if (!note) return;
    attachError = null;
    try {
      await api.notes.attachmentKeep(note.id, a.name);
    } catch (e) {
      attachError = formatError(e);
    }
    await loadAttachments();
  }

  /** Insert a Markdown link to the attachment at the cursor. */
  function insertAttachmentLink(a: NoteAttachment) {
    const rel = markdownDestination(attachmentHref(a.rel_path));
    const link = `${a.is_image ? '!' : ''}[${a.name}](${rel})`;
    if (mode === 'rich') { richEditor?.insertMarkdown(link); return; }
    const pos = textareaEl?.selectionStart ?? contentValue.length;
    const before = contentValue.slice(0, pos);
    const pad = before.length && !before.endsWith('\n') ? '\n' : '';
    const snippet = `${pad}${link}\n`;
    applyEdit({ text: before + snippet + contentValue.slice(pos), selStart: pos + snippet.length, selEnd: pos + snippet.length });
  }

  /** Small clipboard payloads only (pasted images); files from disk go through `uploadPaths`. */
  async function uploadFiles(files: File[]) {
    if (!note || readonly) return;
    attachError = null;
    try {
      for (const f of files) {
        const bytes = new Uint8Array(await f.arrayBuffer());
        const name = f.name || `pasted-${Date.now()}.${f.type.split('/')[1] ?? 'bin'}`;
        insertAttachmentLink(await api.notes.attachmentAdd(note.id, name, bytes));
      }
    } catch (e) {
      attachError = formatError(e);
    }
    await loadAttachments();
  }

  /** Stream local files (picker, paste/drop of file references) into the note's attachments. */
  async function uploadPaths(paths: string[]) {
    if (!note || readonly) return;
    attachError = null;
    for (const p of paths) {
      try {
        insertAttachmentLink(await api.notes.attachmentAddFromPath(note.id, p));
      } catch (e) {
        attachError = formatError(e);
        attachmentsOpen = true;
      }
    }
    await loadAttachments();
  }

  async function pickFiles() {
    await uploadPaths(await pickNativeFiles());
  }

  // ── Audio / video recording ──

  /** Kind being recorded; null while the recorder dialog is closed. */
  let recording = $state<MediaKind | null>(null);
  let mediaPrefs = $state<MediaPrefs>(loadPrefs());
  const mt = $derived(mediaT($locale));

  function setMediaPrefs(next: MediaPrefs) {
    mediaPrefs = next;
    savePrefs(next);
  }

  /** Stores the take as an attachment and links it at the cursor. */
  async function storeCapture(file: CaptureFile) {
    recording = null;
    if (!note || readonly) return;
    attachError = null;
    try {
      const bytes = new Uint8Array(await file.blob.arrayBuffer());
      insertAttachmentLink(await api.notes.attachmentAdd(note.id, file.name, bytes));
    } catch (e) {
      attachError = formatError(e);
    }
    await loadAttachments();
  }

  /** Files copied in the OS file manager: the webview hides their paths, so read them via Rust. */
  async function pasteClipboardFiles() {
    const paths = await api.notes.clipboardFilePaths();
    if (paths.length) await uploadPaths(paths);
  }

  // Source-mode paste: image bytes upload; hidden file references copied via the OS clipboard
  function onPaste(e: ClipboardEvent) {
    const files = Array.from(e.clipboardData?.files ?? []);
    if (files.length) { e.preventDefault(); void uploadFiles(files); return; }
    if (pasteHasHiddenFiles(e.clipboardData)) { e.preventDefault(); void pasteClipboardFiles(); }
  }

  // OS file drops arrive via Tauri's native drag-drop (dragDropEnabled), not the webview.
  let panesEl: HTMLElement | null = $state(null);

  function pointInEl(el: HTMLElement | null, x: number, y: number): boolean {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    return x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
  }

  // Tauri reports the drop position in physical pixels, except on Linux (GTK logical pixels).
  const dropScale = () => (navigator.userAgent.includes('Linux') ? 1 : window.devicePixelRatio || 1);

  async function onOsDrop(paths: string[], posX: number, posY: number) {
    if (!note || readonly || paths.length === 0) return;
    const x = posX / dropScale();
    const y = posY / dropScale();
    if (!pointInEl(panesEl, x, y)) return;
    if (mode === 'rich') richEditor?.caretAtCoords(x, y);
    await uploadPaths(paths);
  }

  onMount(() => {
    if (!('__TAURI_INTERNALS__' in window)) return;
    // Entity names for chips, suggestions and context cards
    void ensureEntitiesLoaded();
    let unlisten: (() => void) | null = null;
    let unlistenSync: (() => void) | null = null;
    let unlistenCleaned: (() => void) | null = null;
    let unlistenStatus: (() => void) | null = null;
    let unlistenTransfer: (() => void) | null = null;
    let disposed = false;
    void api.notes.attachmentPolicyGet().then((p) => (askAboveBytes = p.ask_above_mib * 1024 * 1024)).catch(() => {});
    void onAttachmentTransfer((all) => {
      const id = note?.id;
      transfers = new Map([...all].filter(([, x]) => x.note_id === id));
      if ([...all.values()].some((x) => x.note_id === id && x.finished)) void loadAttachments();
    }).then((un) => { if (disposed) un(); else unlistenTransfer = un; });
    // Sync status drives the conflict banner
    void syncStore.listen().then((un) => { if (disposed) un(); else unlistenStatus = un; });
    void import('@tauri-apps/api/webview').then(({ getCurrentWebview }) =>
      getCurrentWebview().onDragDropEvent((event) => {
        if (event.payload.type !== 'drop') return;
        void onOsDrop(event.payload.paths, event.payload.position.x, event.payload.position.y);
      }),
    ).then((un) => { if (disposed) un(); else unlisten = un; });
    // The device removed files that were no longer in a text: the lines of the panel change
    void import('@tauri-apps/api/event').then(({ listen }) =>
      listen('notes://attachments-cleaned', () => { void loadAttachments(); }),
    ).then((un) => { if (disposed) un(); else unlistenCleaned = un; });
    // Attachments pulled by vault sync for the open note
    void import('@tauri-apps/api/event').then(({ listen }) =>
      listen<string>('notes://attachments-changed', (event) => {
        if (event.payload === note?.id) void loadAttachments();
      }),
    ).then((un) => { if (disposed) un(); else unlistenSync = un; });
    return () => { disposed = true; unlisten?.(); unlistenSync?.(); unlistenCleaned?.(); unlistenStatus?.(); unlistenTransfer?.(); };
  });

  // Resizable history panel
  function loadHistWidth(): number {
    try {
      const v = localStorage.getItem('notes-history-width');
      if (v) return parseFloat(v);
    } catch {}
    return 31;
  }

  let editorWrapEl: HTMLElement | null = $state(null);
  let histWidthPct = $state(loadHistWidth());
  let histDragging = $state(false);
  let histHovered = $state(false);

  function startHistDrag(e: MouseEvent) {
    e.preventDefault();
    histDragging = true;

    function onMove(ev: MouseEvent) {
      if (!editorWrapEl) return;
      const rect = editorWrapEl.getBoundingClientRect();
      const histPct = ((rect.right - ev.clientX) / rect.width) * 100;
      histWidthPct = Math.max(20, Math.min(50, histPct));
      try { localStorage.setItem('notes-history-width', String(histWidthPct)); } catch {}
    }

    function onUp() {
      histDragging = false;
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    }

    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  }

  // Last note/query/mode that already moved the caret to the search match
  let searchHighlightKey = '';
  // Select the list search match when the note, query, or mode changes
  $effect(() => {
    const query = notesStore.searchQuery;
    const noteId = note?.id;
    const editorMode = mode;
    if (!query || !noteId) {
      if (!query) searchHighlightKey = '';
      return;
    }
    const content = untrack(() => contentValue);
    if (!content) return;
    if (editorMode !== 'rich' && !textareaEl) return;
    const key = `${noteId}\0${query}\0${editorMode}`;
    if (key === searchHighlightKey) return;
    searchHighlightKey = key;
    if (editorMode === 'rich') {
      tick().then(() => richEditor?.selectText(query));
      return;
    }
    const idx = content.toLowerCase().indexOf(query.toLowerCase());
    if (idx < 0) return;
    tick().then(() => {
      if (!textareaEl) return;
      textareaEl.setSelectionRange(idx, idx + query.length);
      const linesBefore = content.substring(0, idx).split('\n').length - 1;
      const lineHeight = parseFloat(getComputedStyle(textareaEl).lineHeight) || 22;
      textareaEl.scrollTop = Math.max(0, linesBefore * lineHeight - textareaEl.clientHeight / 3);
      textareaEl.focus();
    });
  });

  const contextChips = $derived.by(() => {
    if (!note) return [];
    const chips: { kind: string; label: string; color?: string; onremove?: () => void }[] = [];

    const folderIds = notesStore.list.find(n => n.id === note.id)?.folder_ids ?? [];
    for (const fid of folderIds) {
      const folder = folders.find(f => f.id === fid);
      if (folder) {
        chips.push({
          kind: 'folder',
          label: folder.name,
          color: folder.color,
          onremove: () => notesStore.removeNoteFolder(note!.id, fid),
        });
      }
    }

    for (const b of note.bindings) {
      const parsed = parseBinding(b);
      if (!parsed) continue;
      const owner = directory.get(parsed.kind);
      const onremove = owner?.link
        ? () => owner.link!.remove(parsed.value, `note:${note!.id}`)
        : () => notesStore.removeNoteBinding(note!.id, b);
      if (isEntityKind(parsed.kind)) {
        const entity = entitySummary(parsed.kind, parsed.value);
        // A workspace keeps the user's colour; another entity and a domain are neutral, told by the mark.
        if (entity) chips.push({ kind: parsed.kind, label: entity.name, color: entity.color || undefined, onremove });
      } else if (parsed.kind === 'domain') {
        chips.push({ kind: 'domain', label: parsed.value, onremove });
      }
    }

    return chips;
  });

  const formatUpdatedAt = (iso: string): string => relTime(iso, $locale);

  async function confirmDeleteForever() {
    if (!note) return;
    const id = note.id;
    const yes = await ask({
      title: $t('note_delete_title'),
      message: $t('note_delete_body1') + ' ' + $t('note_delete_body2'),
      confirmLabel: $t('note_delete_confirm'),
      variant: 'danger',
      icon: 'trash-2',
    });
    if (yes) await notesStore.deleteForever(id);
  }

  // The store takes the restored body in (contentRev), and the editor with it.
  function onHistoryRestore(restoredNote: Note) {
    if (note && restoredNote.id === note.id) notesStore.takeRestored(restoredNote);
    showHistory = false;
  }

  function onHistoryMerge(historyId: string) {
    mergeHistoryId = historyId;
  }

  function onMergeResolved(mergedContent: string) {
    if (!note) return;
    setContent(mergedContent);
    mergeHistoryId = null;
    showHistory = false;
  }

  async function loadSyncConflict(id: string) {
    const view = await api.sync.conflictGet(id);
    syncConflictToken = view.token;
    syncLocalDevice = view.local_device;
    syncRemoteDevice = view.remote_device;
    return view.merge;
  }

  /** Closes only after the note and status reloaded; a stale conflict is reloaded instead. */
  async function onSyncConflictResolved(mergedContent: string) {
    if (!note) return;
    const id = note.id;
    let resolved = false;
    try {
      await api.sync.conflictResolve(id, syncConflictToken, mergedContent);
      resolved = true;
      const fresh = await api.notes.get(id);
      onHistoryRestore(fresh);
      await syncStore.refresh();
      showSyncConflict = false;
    } catch (e) {
      if (hasErrorCode(e, 'conflict_changed')) {
        syncConflictKey++;
        return;
      }
      syncStore.error = formatError(e);
      // The resolution may be stored although a step after it failed: show what is on disk.
      if (resolved) {
        try {
          onHistoryRestore(await api.notes.get(id));
        } catch {
          /* the error above stays */
        }
      }
    }
  }

  function onTitleChange() {
    notesStore.onTitleChange(titleValue);
  }

  function onBodyChange() {
    notesStore.onContentChange(contentValue);
    updateWikiState();
    updateTplState();
  }

  const saveLabel: Record<string, string> = {
    saved: $t('common_saved'),
    saving: $t('note_status_saving'),
    unsaved: $t('note_status_unsaved'),
    failed: $t('note_status_error'),
    external: $t('note_status_external'),
  };

  const saveIcon: Record<string, string> = {
    saved: 'check',
    saving: 'loader',
    unsaved: 'circle',
    failed: 'alert-circle',
    external: 'alert-triangle',
  };

  // Unsaved changes, or typed in lately: the update the network asks for does
  // not take the screen from them (core/ui/busy). A note only open does not hold it.
  $effect(() =>
    registerBusy(
      'editor',
      () => !!note && (['unsaved', 'saving', 'failed'].includes(saveStatus) || typedRecently()),
    ),
  );
</script>

{#if !note}
  <div class="empty-state editor-empty">
    <Icon name="notes" size={28} />
    <p>{$t('note_empty_hint')}</p>
  </div>
{:else}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="editor-wrap" bind:this={editorWrapEl} class:is-dragging={histDragging}>
  <div class="editor">
    <!-- Plates of the page (core/ui/Notice): buttons secondary, the main one last. -->
    {#if note.has_draft || syncConflict || (pendingFetch.length && fetchDismissed !== note.id) || externalChange}
      <div class="plates">
        {#if note.has_draft}
          <Notice tone="warn">
            {$t('note_draft_found')}
            {#snippet action()}
              <button class="btn btn-ghost btn-sm" type="button" onclick={() => notesStore.discardDraft(note!.id)}>{$t('note_draft_discard')}</button>
              <button class="btn btn-ghost btn-sm" type="button" onclick={() => notesStore.recoverDraft(note!.id)}>{$t('note_draft_recover')}</button>
            {/snippet}
          </Notice>
        {/if}

        <!-- Sync conflict: the file stays untouched until resolved -->
        {#if syncConflict}
          <Notice tone="warn">
            {$t('note_sync_conflict')}
            {#snippet action()}
              <button class="btn btn-ghost btn-sm" type="button" onclick={() => (showSyncConflict = true)}>{$t('note_sync_conflict_resolve')}</button>
            {/snippet}
          </Notice>
        {/if}

        <!-- Vault-only attachments above the prompt size -->
        {#if pendingFetch.length && fetchDismissed !== note.id}
          <Notice tone="info">
            {$t('note_att_fetch_prompt', { n: String(pendingFetch.length), size: formatBytes(pendingFetchBytes) })}
            {#snippet action()}
              <button class="btn btn-ghost btn-sm" type="button" onclick={() => (fetchDismissed = note!.id)}>{$t('common_later')}</button>
              <button class="btn btn-ghost btn-sm" type="button" onclick={fetchPending}>{$t('note_att_fetch_yes')}</button>
            {/snippet}
          </Notice>
        {/if}

        <!-- Changed outside: the same plate and order on a phone (MobileNotePage) -->
        {#if externalChange}
          <Notice tone="info">
            {$t('note_external_change')}
            {#snippet action()}
              <button class="btn btn-ghost btn-sm" type="button" onclick={() => notesStore.discardExternalChange()}>{$t('note_external_keep')}</button>
              <button class="btn btn-ghost btn-sm" type="button" onclick={() => notesStore.acceptExternalChange()}>{$t('note_external_accept')}</button>
            {/snippet}
          </Notice>
        {/if}
      </div>
    {/if}

    <div class="editor-header">
      <div class="title-wrap"
        onmouseenter={() => titleHovered = true}
        onmouseleave={() => titleHovered = false}
      >
        <input
          bind:this={titleInputEl}
          bind:value={titleValue}
          type="text"
          class="title-input"
          placeholder={$t('notes_title_placeholder')}
          maxlength="100"
          readonly={notesStore.noteLoading}
          oninput={onTitleChange}
        />
        {#if titleHovered}
          <span class="title-hint"><Icon name="pencil" size={12} /></span>
        {/if}
      </div>
      <div class="header-right">
        <span class="updated-at">{formatUpdatedAt(note.updated_at)}</span>
        {#if showContext}
          <button
            class="icon-action"
            class:active={contextOpen}
            onclick={toggleContext}
            title={$t('ctx_title')}
            aria-label={$t('ctx_title')}
          >
            <Icon name="file-text" size={13} />
            {#if contextCount > 0}<span class="att-count">{contextCount}</span>{/if}
          </button>
        {/if}
        <span
          class="save-status-icon status-{saveStatus}"
          title={saveLabel[saveStatus] ?? $t('common_saved')}
          class:spinning={saveStatus === 'saving'}
        >
          <Icon name={saveIcon[saveStatus] ?? 'check'} size={14} />
        </span>
        <button
          class="icon-action"
          class:active={attachmentsOpen}
          onclick={() => (attachmentsOpen = !attachmentsOpen)}
          title={$t('note_att_title')}
        >
          <Icon name="paperclip" size={13} />
          {#if attachments.length > 0}<span class="att-count">{attachments.length}</span>{/if}
        </button>
        <button
          class="icon-action"
          class:active={linksOpen}
          onclick={() => (linksOpen = !linksOpen)}
          title={$t('note_links_title')}
        >
          <Icon name="link" size={13} />
        </button>
        <button
          class="icon-action"
          class:active={showHistory}
          onclick={() => { showHistory = !showHistory; mergeHistoryId = null; }}
          title={$t('notes_history_title')}
        >
          <Icon name="clock" size={13} />
        </button>
      </div>
    </div>
    <!-- Tags, folders and bound objects: a row of their own, wrapping, so nothing is cut -->
    <div class="editor-labels">
        <NoteTagsInput
          selectedTags={note.tags}
          {allTags}
          onchange={(tagNames) => notesStore.setTags(note!.id, tagNames)}
          {contextChips}
          {folders}
          activeFolderIds={notesStore.list.find(n => n.id === note.id)?.folder_ids ?? []}
          onaddFolder={(folderId) => notesStore.addNoteFolder(note!.id, folderId)}
          activeBindings={note.bindings}
          onaddBinding={(binding) => bindEntity(note!.id, binding)}
        />
    </div>

    {#if contextOpen}
      <NoteContext
        noteId={note.id}
        bindings={note.bindings}
        {mentions}
        focus={contextFocus}
        {readonly}
        onbind={(b) => bindEntity(note!.id, b)}
        onunbind={(b) => notesStore.removeNoteBinding(note!.id, b)}
      />
    {/if}

    <div class="note-content">
      <NoteToolbar
        {mode}
        {findOpen}
        disabled={readonly}
        onaction={runAction}
        onmode={setMode}
        ontogglefind={() => (findOpen ? (findOpen = false) : openFind())}
      />
      {#if findOpen}
        <NoteFindBar
          bind:this={findBar}
          textarea={textareaEl}
          content={contentValue}
          {readonly}
          onreplace={setContent}
          onclose={() => { findOpen = false; textareaEl?.focus(); }}
        />
      {/if}
      <div class="panes" bind:this={panesEl}>
        {#if mode === 'rich'}
          {#key note.id}
            <NoteRichEditor
              bind:this={richEditor}
              content={contentValue}
              baseDir={note.base_dir}
              noteId={note.id}
              {knownAttachments}
              {readonly}
              placeholder={$t('note_content_placeholder')}
              notes={notesStore.list}
              excludeId={note.id}
              onchange={setContent}
              onwikilink={openWikiLink}
              {placeholderText}
              placeholderPreview={isTemplateNote ? undefined : previewPlaceholder}
              onfiles={uploadFiles}
              onclipboardfiles={pasteClipboardFiles}
              onhotkey={onRichHotkey}
            />
          {/key}
        {:else}
          <textarea
            bind:this={textareaEl}
            bind:value={contentValue}
            class="editor-body"
            placeholder={$t('note_content_placeholder')}
            oninput={onBodyChange}
            onkeydown={onEditorKeydown}
            onpaste={onPaste}
            onblur={() => { wikiOpen = false; tplOpen = false; }}
            {readonly}
            spellcheck="false"
          ></textarea>
          {#if wikiOpen}
            <WikiLinkPicker
              bind:this={wikiPicker}
              bind:index={wikiIndex}
              query={wikiQuery}
              notes={notesStore.list}
              excludeId={note.id}
              anchor={textareaEl}
              caret={() => (textareaEl ? textareaCaret(textareaEl, textareaEl.selectionStart) : null)}
              onpick={pickWikiLink}
            />
          {:else if tplOpen}
            <PlaceholderPicker
              bind:this={tplPicker}
              bind:index={tplIndex}
              query={tplQuery}
              preview={isTemplateNote ? undefined : previewPlaceholder}
              anchor={textareaEl}
              caret={() => (textareaEl ? textareaCaret(textareaEl, textareaEl.selectionStart) : null)}
              onpick={pickPlaceholder}
            />
          {/if}
        {/if}
      </div>
      {#if linksOpen}
        <NoteLinks noteId={note.id} version={linksVersion} onopen={(id) => notesStore.openNote(id)} oncreate={openWikiLink} />
      {/if}
      {#if attachmentsOpen}
        <NoteAttachments
          noteId={note.id}
          baseDir={note.base_dir}
          {attachments}
          {readonly}
          {transfers}
          error={attachError}
          oninsert={insertAttachmentLink}
          onchanged={loadAttachments}
          onremove={removeAttachment}
          onpick={pickFiles}
          onrecord={(kind) => (recording = kind)}
          onfetch={fetchAttachment}
          onkeep={keepAttachment}
        />
      {/if}
    </div>

    <div class="editor-footer">
      <span class="footer-meta">
        {note.format.toUpperCase()}
        <!-- The scope of the note: a profile or a workspace binding (a site or another object is not one) -->
        {#if note.bindings.some((b) => b.startsWith('profile:'))}
          · {$t('ctx_kind_profile')}
        {:else if note.bindings.some((b) => b.startsWith('workspace:'))}
          · {$t('ctx_kind_workspace')}
        {/if}
        · {$t('note_stats', { w: String(stats.words), c: String(stats.chars) })}
      </span>
      <div class="footer-actions">
        {#if note.deleted}
          <button
            class="icon-action"
            onclick={() => note && notesStore.restoreNote(note.id)}
            title={$t('common_restore')}
          >
            <Icon name="rotate-ccw" size={13} />
          </button>
          <button
            class="icon-action icon-danger"
            onclick={confirmDeleteForever}
            title={$t('note_btn_delete_forever')}
          >
            <Icon name="trash-2" size={13} />
          </button>
        {:else}
          <button
            class="icon-action"
            onclick={() => note && notesStore.togglePin(note.id)}
            title={note.pinned ? $t('note_btn_unpin') : $t('note_btn_pin')}
            class:active={note.pinned}
          >
            <Icon name="pin" size={13} />
          </button>
          {#if note.archived}
            <button
              class="icon-action active"
              onclick={() => note && notesStore.restoreNote(note.id)}
              title={$t('note_btn_unarchive')}
            >
              <Icon name="archive" size={13} />
            </button>
          {:else}
            <button
              class="icon-action"
              onclick={() => note && notesStore.archiveNote(note.id)}
              title={$t('note_btn_archive')}
            >
              <Icon name="archive" size={13} />
            </button>
          {/if}
          <button
            class="icon-action"
            onclick={() => note && api.notes.openExternal(note.id)}
            title={$t('note_btn_open_external')}
          >
            <Icon name="external-link" size={13} />
          </button>
          <button
            class="icon-action icon-danger"
            onclick={() => note && notesStore.deleteNote(note.id)}
            title={$t('note_btn_delete')}
          >
            <Icon name="trash-2" size={13} />
          </button>
        {/if}
      </div>
    </div>

    {#if mergeHistoryId}
      {@const noteId = note.id}
      {@const historyId = mergeHistoryId}
      <NoteHistoryMerge
        load={() => api.notes.historyMerge(noteId, historyId)}
        onresolved={onMergeResolved}
        oncancel={() => (mergeHistoryId = null)}
      />
    {:else if showSyncConflict}
      {@const noteId = note.id}
      {#key syncConflictKey}
        <NoteHistoryMerge
          load={() => loadSyncConflict(noteId)}
          localTitle={$t('notes_merge_local')}
          remoteTitle={$t('notes_merge_remote')}
          localName={syncLocalDevice || $t('notes_merge_this_device')}
          remoteName={syncRemoteDevice}
          oursAction={$t('note_sync_conflict_accept_local')}
          bothAction={$t('notes_merge_keep_both')}
          theirsAction={$t('note_sync_conflict_accept_remote')}
          onresolved={onSyncConflictResolved}
          oncancel={() => (showSyncConflict = false)}
        />
      {/key}
    {/if}
  </div>

  {#if showHistory}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="col-resizer hist-resizer"
      class:active={histHovered || histDragging}
      onmousedown={startHistDrag}
      onmouseenter={() => (histHovered = true)}
      onmouseleave={() => (histHovered = false)}
    ></div>
    <div class="history-wrap" style="--hist-w: {histWidthPct}%">
      <NoteHistoryPanel
        noteId={note.id}
        onrestore={onHistoryRestore}
        onmerge={onHistoryMerge}
        onclose={() => (showHistory = false)}
      />
    </div>
  {/if}
  </div>

  <Dialog open={recording !== null} title={recording ? mt(recording) : ''} width="560px" closeOnBackdrop={false} onclose={() => (recording = null)}>
    {#if recording}
      {@const kind = recording}
      <div class="rec-dialog">
        <MediaPrefsBar {kind} prefs={mediaPrefs} t={mt} onprefs={setMediaPrefs} />
        {#key `${kind}:${mediaPrefs.videoHeight}`}
          <CaptureScreen
            {kind}
            prefs={mediaPrefs}
            t={mt}
            embedded
            ondone={storeCapture}
            oncancel={() => (recording = null)}
            onfacing={(facing) => setMediaPrefs({ ...mediaPrefs, facing })}
          />
        {/key}
      </div>
    {/if}
  </Dialog>
{/if}

<style>
  .rec-dialog { display: flex; flex-direction: column; gap: var(--sp-3); }

  /* .empty-state covers the centering; keep only the delta needed to fill the editor pane */
  .editor-empty {
    flex: 1;
    font-size: var(--fs-sm);
  }

  .editor-wrap {
    flex: 1;
    display: flex;
    overflow: hidden;
    position: relative;
    min-width: 0;
    container: note-editor-wrap / inline-size;
  }

  .editor-wrap.is-dragging {
    user-select: none;
    cursor: col-resize;
  }

  .col-resizer {
    width: 8px;
    flex-shrink: 0;
    cursor: col-resize;
    position: relative;
    background: transparent;
  }

  .col-resizer::before {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: 50%;
    width: 1px;
    transform: translateX(-50%);
    background: var(--border);
    transition: background 0.15s, width 0.1s;
  }

  .col-resizer.active::before {
    background: var(--accent);
    width: 2px;
  }

  .history-wrap {
    flex-shrink: 0;
    display: flex;
    overflow: hidden;
    width: var(--hist-w);
    min-width: 220px;
  }
  /* Too narrow for the text and the history side by side (the table view of
     Notes, a drawer): the history opens over the editor's right side instead
     of squeezing the note to a few characters. */
  @container note-editor-wrap (max-width: 640px) {
    .hist-resizer { display: none; }
    .history-wrap {
      position: absolute;
      top: 0;
      right: 0;
      bottom: 0;
      z-index: 4;
      width: min(100%, 340px);
      border-left: 1px solid var(--border);
      box-shadow: var(--shadow-lg);
    }
  }

  .editor {
    flex: 1;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    position: relative;
    min-width: 0;
    container: note-editor / inline-size;
  }

  .plates { display: flex; flex-direction: column; gap: var(--sp-2); padding: var(--sp-2) var(--sp-3) 0; flex-shrink: 0; }

  .editor-header {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    min-height: 44px;
    padding: var(--sp-1) var(--sp-4) 0;
    flex-shrink: 0;
  }

  .editor-labels {
    display: flex;
    align-items: center;
    min-height: 32px;
    padding: 0 var(--sp-4) var(--sp-2);
    flex-shrink: 0;
    border-bottom: 1px solid var(--border);
  }

  .title-wrap {
    display: flex;
    align-items: center;
    gap: 0.3rem;
    flex: 1;
    min-width: 0;
  }

  .title-hint {
    color: var(--accent-text);
    flex-shrink: 0;
    display: flex;
    align-items: center;
  }

  .title-input {
    height: auto;
    background: none;
    border: none;
    outline: none;
    box-shadow: none;
    font-size: var(--fs-lg);
    font-weight: var(--fw-extrabold);
    letter-spacing: var(--ls-tight);
    color: var(--text);
    padding: 0;
    min-width: 0;
    flex: 1;
  }

  .title-input::placeholder { color: var(--text-3); }

  .header-right {
    display: flex;
    align-items: center;
    gap: 0.4rem;
    flex-shrink: 0;
    margin-left: auto;
  }

  .updated-at {
    font-size: var(--fs-xs);
    color: var(--text-3);
    white-space: nowrap;
  }

  /* A narrow editor (history panel open, small window) keeps the title and the buttons */
  @container note-editor (max-width: 480px) {
    .updated-at { display: none; }
  }

  .save-status-icon {
    flex-shrink: 0;
    display: flex;
    align-items: center;
    line-height: var(--lh-icon);
  }

  .save-status-icon.status-saved    { color: var(--success-text); }
  .save-status-icon.status-saving   { color: var(--accent-text); }
  .save-status-icon.status-unsaved  { color: var(--warn-text); }
  .save-status-icon.status-failed   { color: var(--danger-text); }
  .save-status-icon.status-external { color: var(--warn-text); }

  .spinning :global(svg) {
    animation: spin 1s linear infinite;
  }

  .note-content {
    flex: 1;
    /* Never squeezed to nothing by the context cards above it. */
    min-height: 180px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    margin: var(--sp-2) var(--sp-3) var(--sp-3);
    /* The editor lies on the pane itself (the design kit): no frame of its own. */
    border: 1px solid transparent;
    border-radius: var(--radius);
    background: transparent;
  }

  .panes {
    position: relative;
    flex: 1;
    display: flex;
    /* The text keeps a few lines under an open links or attachments panel, and
       is clipped by its own box instead of painting under the panel. */
    min-height: 96px;
    overflow: hidden;
  }
  .panes > :global(*) { flex: 1; min-width: 0; }

  .editor-body {
    flex: 1;
    padding: var(--sp-3) var(--sp-5);
    background: none;
    border: none;
    outline: none;
    resize: none;
    font-size: var(--fs-body);
    line-height: var(--lh-base);
    color: var(--text-body);
    font-family: var(--font-mono);
    overflow-y: auto;
  }

  .editor-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.4rem var(--sp-3);
    border-top: 1px solid var(--border);
    flex-shrink: 0;
  }

  .footer-meta {
    font-size: var(--fs-xs);
    color: var(--text-3);
    font-family: var(--font-mono);
  }

  .footer-actions {
    display: flex;
    gap: 0.1rem;
  }

  .icon-action {
    background: none;
    border: none;
    cursor: pointer;
    color: var(--text-2);
    padding: var(--sp-1);
    border-radius: var(--radius-sm);
    display: flex;
    align-items: center;
    transition: color 0.15s, background 0.15s;
  }

  .icon-action:hover { color: var(--text); background: var(--surface); }
  .att-count {
    font-size: var(--fs-xs);
    font-family: var(--font-mono);
    margin-left: 2px;
  }
  .icon-action.active { color: var(--accent-text); }
  .icon-danger:hover { color: var(--danger-text) !important; }
</style>
