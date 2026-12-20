<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { restoresText } from '../pq/logic';
  import { drafts, draftsLoaded, markdownDrafts, setDraft } from '../shared/drafts.svelte';
  import { applyMark, markOfKey, type Mark } from './format';
  import { commandsFor, stepRow, typedCommand } from './bot-commands';
  import { readingOf } from '../content/markdown';
  import { classifyPaste, takePictures } from '../media/clipboard';
  import { untrack, type Snippet } from 'svelte';
  import { kept, pressed } from './sendWait';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import ContextMenu, { type MenuEntry } from '$lib/core/ui/ContextMenu.svelte';
  import EmojiPicker from '../shared/emoji/EmojiPicker.svelte';
  import { usageStore } from '../shared/emoji/usageStore.svelte';
  import { onKeyboard } from '../shared/keyboard';
  import { holdBack } from '$lib/core/ui/sheetBack';
  import RecorderBar from '../media/RecorderBar.svelte';
  import CircleRecorder from '../media/CircleRecorder.svelte';
  import TouchRecorder from '../media/TouchRecorder.svelte';
  import { edgeHold } from '../shared/edge-hold';
  import { HOLD_MS, IDLE, step, type Gesture, type GestureEvent } from './record-gesture';
  import { captureSupported, type Captured } from '../media/capture';
  import { mediaOf, type MessengerMessage, type MessengerRecording, type TextFormat } from '../api';
  import type { BotCommand } from '../generated/profile';
  import { replyLine, replyThumb } from '../push/wording';
  import { PHONE_OS } from '../phone';

  interface Props {
    disabled?: boolean;
    placeholder?: string;
    replyTo: MessengerMessage | null;
    editing: MessengerMessage | null;
    peerTitle: string;
    oncancel: () => void;
    /** `fmt`: `md` when the words go as Markdown (the format menu was used). */
    onsend: (text: string, fmt: TextFormat | null) => Promise<void>;
    /** Buttons next to the input (attach); on a phone they stand inside the field. */
    tools?: Snippet;
    /** Keeps an unsent text per conversation. */
    draftKey?: string;
    /** Arrow up in an empty field: edit my last message. */
    oneditlast?: () => void;
    /** Voice messages and circles; absent or `false` hides the buttons. */
    onrecording?: (rec: MessengerRecording) => Promise<void>;
    canRecord?: boolean;
    /** Take the focus when a conversation opens (not on a phone: it would raise the keyboard). */
    autofocus?: boolean;
    /** Picked files that wait above the field: being read in, or ready to go with the text as their caption. */
    attached?: "loading" | "ready" | null;
    attachments?: Snippet;
    /** Files pasted into the field (a screenshot, a copied file); absent: a paste is text only. */
    onpastefiles?: (files: File[]) => void;
    /** A paste that names something to attach the webview does not hand over: read the clipboard itself. */
    onpasteclipboard?: () => void;
    /** Whether an attachment may be added now: else a paste is text only, and a keyboard's pictures are not taken. */
    canattach?: boolean;
    /**
     * The words go as Markdown unless the user says otherwise (a channel's
     * posts and comments): the field starts in Markdown, a small «MD» beside
     * it on a computer (the chip on a phone) turns it to plain and back.
     */
    markdown?: boolean;
    /** The ⤢ button: the words typed (and whether they are Markdown) go to a bigger editor; the field is emptied. */
    onexpand?: (text: string, md: boolean) => void;
    /**
     * The commands of the bot on the other side, as its profile lists them:
     * a field that begins with `/` shows those its name begins with over the
     * field, the «/» beside the smile shows them all; one picked goes at once
     * as the message `/name`.
     */
    commands?: BotCommand[];
  }
  let {
    disabled = false, placeholder, replyTo, editing, peerTitle, oncancel, onsend, tools, draftKey, oneditlast,
    onrecording, canRecord = true, autofocus = true, attached = null, attachments, onpastefiles, onpasteclipboard, canattach = true,
    markdown = false, onexpand, commands = [],
  }: Props = $props();

  let emojiOpen = $state(false);

  // The phone (design kit, M23): the emoji panel takes the place of the
  // on-screen keyboard under the composer, at its height, so the composer does
  // not jump. The field keeps the caret with inputmode="none" (the keyboard
  // stays down); the smile button turns into a keyboard and back. The panel's
  // height is what the keyboard leaves free of the keyboard's own height: it
  // grows as the keyboard goes down and shrinks as it comes up.
  // 'open' — the panel; 'tokb' — giving way to the keyboard; 'down' — both going.
  // Like a sheet, the panel can be pulled up by its grip (to look for an
  // emoji), and folded by its button.
  let dock = $state<'' | 'open' | 'tokb' | 'down'>('');
  /** How far from a side the system's swipe back may start (Android's widest setting, in CSS px). */
  const EDGE_PX = 40;
  let expanded = $state(false);
  let dragH = $state<number | null>(null);
  /** The height animates — not while it follows the keyboard or a finger (the composer would jump). */
  let glide = $state(true);
  let kbNow = $state(0);
  let kbH = $state(280);
  let root = $state<HTMLDivElement | null>(null);
  $effect(() => {
    if (!touch) return;
    return onKeyboard((inset) => {
      kbNow = inset;
      if (inset > 120) kbH = inset;
    });
  });
  const maxH = () => Math.round(window.innerHeight * 0.72);
  const baseH = $derived(Math.max(kbH - kbNow, 0));
  const dockH = $derived(
    dragH ?? (dock === 'down' || dock === '' ? 0 : dock === 'open' && expanded ? Math.max(maxH() - kbNow, 0) : baseH),
  );
  // With the panel the composer gives up its bottom padding (10 + the home
  // indicator) and the panel takes it in: the row above stays exactly where
  // it was in every step. The keyboard's inset already holds the home
  // indicator, so a panel in its place adds the 10 alone — the same gap above
  // it as above the keyboard, which then seems to slide over the panel; an
  // empty one is the padding itself.
  const dockCss = $derived(dockH > 0 ? `${dockH + 10}px` : 'calc(10px + var(--sab, 0px))');
  // On the iPhone the keyboard's height comes whole and the phone frame (MobileFrame) rises or falls to it over
  // 260 ms: the panel takes or gives back its place over the same time and curve (.dock.ios), so the two always
  // add up to the keyboard and the composer stays where it is. Before, the panel jumped to its height at once
  // (or went at once) while the frame was still moving, and the composer leapt up and slid back on every switch
  // between the smile and the keyboard.
  const IOS = PHONE_OS === 'ios';
  /** The frame's move on the iPhone (MobileFrame .msg-m.ios) and a little more. */
  const IOS_MOVE_MS = 280;
  // Giving way ends when the keyboard is up (or, failing that, after a while); going down after the shrink.
  // On the iPhone the keyboard is «up» before the frame has risen: the panel goes once it has shrunk to nothing.
  $effect(() => {
    const up = dock === 'tokb' && kbNow >= kbH - 8;
    if (up && !IOS) dock = '';
    if (dock !== 'tokb' && dock !== 'down') return;
    const ms = IOS && (up || dock === 'down') ? IOS_MOVE_MS : dock === 'down' ? 220 : 800;
    const timer = setTimeout(() => (dock = ''), ms);
    return () => clearTimeout(timer);
  });
  // The conversation keeps its bottom while the panel changes height (ChatWindow follows the keyboard's event).
  $effect(() => {
    void dockH;
    const timer = setTimeout(() => window.dispatchEvent(new Event('veydan-keyboard')), 220);
    return () => clearTimeout(timer);
  });
  // The system «Назад» takes the panel down first, as it does the keyboard, and only the next one leaves the chat:
  // the open panel holds a place in the history (ROO-558). Given back when it goes another way (the keyboard, a fold).
  $effect(() => {
    if (dock !== 'open') return;
    // Untracked: taking a place in the history writes the page's state, which it also reads.
    return untrack(() => holdBack(() => { closeDock(); el?.blur(); }, 'emojiDock'));
  });
  // A tap outside the composer and the panel takes both down.
  $effect(() => {
    if (dock !== 'open') return;
    const outside = (e: PointerEvent) => {
      if (root?.contains(e.target as Node)) return;
      if ((e.target as HTMLElement).closest?.('.m-sheet, .context-menu, .fmt-top')) return;
      const down = () => { closeDock(); el?.blur(); };
      // A finger down at a side edge may be the system's swipe back: closing here would give the place in the
      // history back and the swipe would leave the chat too (ROO-563). The tap closes on its way up; a swipe the
      // system takes is cancelled, and its back pops the place, which takes the panel down alone.
      if (e.pointerType !== 'mouse' && (e.clientX < EDGE_PX || e.clientX > window.innerWidth - EDGE_PX)) {
        const up = () => { stop(); down(); };
        const stop = () => {
          document.removeEventListener('pointerup', up, true);
          document.removeEventListener('pointercancel', stop, true);
        };
        document.addEventListener('pointerup', up, true);
        document.addEventListener('pointercancel', stop, true);
        return;
      }
      down();
    };
    // The attach button opens its own sheet in the panel's place. Not on the finger going down: the composer
    // would slide down under the finger, and the tap would land on whatever came under it (a picture).
    // The panel goes once the sheet holds its own place in the history (its effect runs in the flush of this
    // click): the panel's place, given back under the sheet's, waits for the sheet to close. Closed at once, the
    // panel's back raced the sheet's step: it took the sheet down (Android: a second tap needed) or, in WebKit,
    // left the chat.
    const attach = (e: MouseEvent) => {
      if (root?.contains(e.target as Node) && (e.target as HTMLElement).closest?.('.attach')) setTimeout(closeDock);
    };
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('click', attach, true);
    return () => {
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('click', attach, true);
    };
  });

  /** Refocus the field so that the browser applies its inputmode (shows or hides the keyboard). */
  function refocus() {
    if (!el) return;
    if (document.activeElement === el) el.blur();
    el.focus({ preventScroll: true });
  }
  function openDock() {
    el?.setAttribute('inputmode', 'none');
    // Over an open keyboard the panel takes its place as the keyboard goes: no animation of its own
    // (Android, where the keyboard's inset follows it frame by frame). The iPhone's frame moves by itself: the panel with it.
    glide = IOS || kbNow < 40;
    expanded = false;
    dock = 'open';
    refocus();
  }
  function toKeyboard() {
    el?.removeAttribute('inputmode');
    glide = true;
    expanded = false;
    dock = 'tokb';
    refocus();
  }
  function closeDock() {
    el?.removeAttribute('inputmode');
    glide = true;
    expanded = false;
    if (dock === 'open') dock = 'down';
  }
  /** The fold button: a pulled-up panel back to its place, otherwise both down. */
  function fold() {
    if (expanded) { glide = true; expanded = false; return; }
    closeDock();
    el?.blur();
  }

  // The grip: a tap pulls the panel up or back; a drag follows the finger and lets go to the nearest place
  // (up, its own place, or down and away).
  let grip: { y: number; h: number; moved: boolean } | null = null;
  function gripDown(e: PointerEvent) {
    e.preventDefault();
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
    grip = { y: e.clientY, h: dockH, moved: false };
  }
  function gripMove(e: PointerEvent) {
    if (!grip) return;
    const dy = e.clientY - grip.y;
    if (!grip.moved && Math.abs(dy) < 6) return;
    grip.moved = true;
    glide = false;
    dragH = Math.min(Math.max(grip.h - dy, 0), maxH());
  }
  function gripUp() {
    if (!grip) return;
    const { moved } = grip;
    grip = null;
    const h = dragH;
    dragH = null;
    glide = true;
    if (!moved) { expanded = !expanded; return; }
    if (h === null) return;
    if (h > baseH + 60) expanded = true;
    else if (h < baseH - 80) { expanded = false; closeDock(); el?.blur(); }
    else expanded = false;
  }
  function toggleEmoji() {
    if (!touch) { emojiOpen = !emojiOpen; return; }
    if (dock === 'open') toKeyboard(); else openDock();
  }
  /** «Стереть» of the panel: the symbol before the caret (a whole emoji, flags and families too). */
  function erase() {
    if (!el) return;
    const a = el.selectionStart ?? text.length;
    const b = el.selectionEnd ?? text.length;
    let from = a;
    if (a === b) {
      if (a === 0) return;
      const before = text.slice(0, a);
      const seg = typeof Intl !== 'undefined' && 'Segmenter' in Intl ? [...new Intl.Segmenter(undefined, { granularity: 'grapheme' }).segment(before)] : null;
      from = seg && seg.length ? seg[seg.length - 1].index : a - 1;
    }
    text = text.slice(0, from) + text.slice(b);
    queueMicrotask(() => { el!.selectionStart = el!.selectionEnd = from; resize(); });
  }
  let recording = $state<"voice" | "circle" | null>(null);
  let recError = $state("");
  const voiceOk = captureSupported("voice");
  const circleOk = captureSupported("circle");

  function startRecording(kind: "voice" | "circle") {
    recError = "";
    emojiOpen = false;
    closeDock();
    recording = kind;
  }

  async function recorded(kind: "voice" | "circle", c: Captured) {
    recording = null;
    endHeld();
    try {
      await onrecording?.({ kind, mime: c.mime, duration_ms: c.durationMs, waveform: kind === "voice" ? c.waveform : undefined, blob: c.blob });
    } catch {
      // The chat shows why; nothing to keep here.
    }
  }

  function recordingFailed(code: string) {
    recording = null;
    endHeld();
    recError = code;
  }

  // On a phone Enter is a new line; sending is the button.
  const touch = typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches;

  // The phone has one record button: a tap switches between voice and circle,
  // a hold records (record-gesture.ts).
  const MODE_KEY = 'veydan.msg.rec.mode';
  function savedMode(): "voice" | "circle" {
    let saved: string | null = null;
    try { saved = localStorage.getItem(MODE_KEY); } catch { /* no storage: the default */ }
    if (!voiceOk) return "circle";
    return saved === "circle" && circleOk ? "circle" : "voice";
  }
  let mode = $state<"voice" | "circle">(savedMode());
  let gesture = $state<Gesture>(IDLE);
  /** What the held button records; stays until it is sent or discarded. */
  let held = $state<"voice" | "circle" | null>(null);
  let heldLocked = $state(false);
  let heldPhase = $state<"recording" | "preview">("recording");
  let heldEl = $state<ReturnType<typeof TouchRecorder> | null>(null);
  let hint = $state("");
  let holdTimer: ReturnType<typeof setTimeout> | null = null;
  let hintTimer: ReturnType<typeof setTimeout> | null = null;

  function endHeld() {
    held = null;
    heldLocked = false;
    heldPhase = "recording";
  }

  function showHint() {
    hint = mode;
    if (hintTimer) clearTimeout(hintTimer);
    hintTimer = setTimeout(() => { hint = ""; }, 1800);
  }

  function act(e: GestureEvent) {
    const r = step(gesture, e);
    gesture = r.g;
    if (r.action === "toggle") {
      if (voiceOk && circleOk) {
        mode = mode === "voice" ? "circle" : "voice";
        try { localStorage.setItem(MODE_KEY, mode); } catch { /* the choice is not kept */ }
      }
      showHint();
    } else if (r.action === "start") {
      hint = "";
      // A computer records in its own windows (RecorderBar, CircleRecorder); the button leaves with the row.
      if (!touch) { gesture = IDLE; startRecording(mode); return; }
      recError = "";
      emojiOpen = false;
      closeDock();
      heldLocked = false;
      heldPhase = "recording";
      held = mode;
      navigator.vibrate?.(12);
    } else if (r.action === "discard") {
      navigator.vibrate?.(20);
      if (heldEl) heldEl.cancel(); else endHeld();
    } else if (r.action === "lock") {
      heldLocked = true;
      navigator.vibrate?.(12);
    } else if (r.action === "release") {
      if (heldEl) heldEl.stop(); else endHeld();
    }
  }

  function recDown(e: PointerEvent) {
    e.preventDefault();
    // A computer: the right or the middle button neither switches nor records.
    if (e.button !== 0) return;
    // Locked or under review: the tap sends, on the lift.
    if (held) return;
    try { (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId); } catch { /* the pointer is already gone */ }
    act({ type: "down", x: e.clientX, y: e.clientY });
    if (holdTimer) clearTimeout(holdTimer);
    holdTimer = setTimeout(() => { holdTimer = null; act({ type: "hold" }); }, HOLD_MS);
  }
  function recMove(e: PointerEvent) {
    if (gesture.phase === "holding") act({ type: "move", x: e.clientX, y: e.clientY });
  }
  function recUp() {
    if (holdTimer) clearTimeout(holdTimer);
    holdTimer = null;
    if (gesture.phase === "idle") { if (held) heldEl?.send(); return; }
    act({ type: "up" });
  }
  function recLost() {
    if (holdTimer) clearTimeout(holdTimer);
    holdTimer = null;
    act({ type: "cancel" });
  }
  // The keyboard on the button of a computer, as the mouse: a short Enter or Space switches, a held one records.
  const recKey = (e: KeyboardEvent) => e.key === "Enter" || e.key === " ";
  function recKeyDown(e: KeyboardEvent) {
    if (!recKey(e)) return;
    e.preventDefault();
    if (e.repeat || gesture.phase !== "idle") return;
    act({ type: "down", x: 0, y: 0 });
    if (holdTimer) clearTimeout(holdTimer);
    holdTimer = setTimeout(() => { holdTimer = null; act({ type: "hold" }); }, HOLD_MS);
  }
  function recKeyUp(e: KeyboardEvent) {
    if (!recKey(e)) return;
    e.preventDefault();
    recUp();
  }

  const MAX_BYTES = 32 * 1024;
  let text = $state('');
  let el = $state<HTMLTextAreaElement | null>(null);

  const bytes = $derived(new TextEncoder().encode(text).length);
  const tooLong = $derived(bytes > MAX_BYTES);
  // Not gated on a send in flight: the next message can be typed and sent
  // while the previous one is still on its way (order is kept by the chat).
  // Picked files go with or without words, once they are read in.
  const canSend = $derived(!disabled && !tooLong && attached !== "loading" && (text.trim().length > 0 || attached === "ready"));
  const canRecordNow = $derived((!!held || (!text.trim() && !attached)) && !editing && !!onrecording && canRecord && !disabled && (voiceOk || circleOk));

  // The «/» menu of a chat with a bot. Typed: the field is `/` and the
  // beginning of a name, no space yet; the list holds the names that begin
  // so. Asked for by the «/» button: all of them, whatever the field holds,
  // until the next key. Esc (or a tap elsewhere) puts it away until the
  // words change.
  let cmdAll = $state(false);
  let cmdAt = $state(0);
  let cmdAway = $state<string | null>(null);
  let cmdBox = $state<HTMLDivElement | null>(null);
  const cmdList = $derived(commandsFor(commands, text, cmdAll));
  const cmdShown = $derived(cmdList.length > 0 && !disabled && !editing && !attached && !recording && !held && !emojiOpen && cmdAway !== text);
  // A new list starts at its first command.
  $effect(() => { void cmdList; cmdAt = 0; });
  $effect(() => {
    if (!cmdShown) return;
    const outside = (e: PointerEvent) => {
      if (root?.contains(e.target as Node) || cmdBox?.contains(e.target as Node)) return;
      cmdAway = text;
      cmdAll = false;
    };
    document.addEventListener('pointerdown', outside, true);
    return () => document.removeEventListener('pointerdown', outside, true);
  });
  function closeCommands() {
    cmdAway = text;
    cmdAll = false;
  }
  function toggleCommands() {
    if (cmdShown) { closeCommands(); return; }
    emojiOpen = false;
    cmdAway = null;
    cmdAll = true;
  }
  function moveCommand(by: number) {
    cmdAt = stepRow(cmdAt, by, cmdList.length);
    queueMicrotask(() => cmdBox?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' }));
  }
  /** A command picked goes into the field, `/name ` with the cursor after the space, for its words to be added and sent as any message: it takes the place of the `/` and the letters typed for it; other words stay after it. */
  function pickCommand(c: BotCommand) {
    const head = `/${c.name} `;
    text = typedCommand(text) !== null ? head : head + text.trimStart();
    cmdAll = false;
    cmdAway = null;
    sel = null;
    queueMicrotask(() => {
      if (!el) return;
      el.focus({ preventScroll: true });
      el.setSelectionRange(head.length, head.length);
      resize();
    });
  }

  // The words go as Markdown: set by the format menu (or by editing a
  // Markdown message), shown as a chip over the field, taken off by its ×.
  // The field holds the marks as they are typed; an empty field is plain.
  let md = $state(false);
  $effect(() => { if (!text) md = markdown; });
  /** The chip of Markdown: shown once it was asked for; where Markdown is the rule it is not news (a computer has «MD» beside the field, the format menu has its switch). */
  const chip = $derived(md && !markdown);

  // Entering edit mode loads the message text; leaving it clears the field.
  let lastEditing: string | null = null;
  $effect(() => {
    const id = editing?.id ?? null;
    if (id === lastEditing) return;
    lastEditing = id;
    text = editing?.text ?? '';
    md = editing ? editing.fmt === 'md' : markdown;
    queueMicrotask(() => { resize(); el?.focus(); });
  });
  $effect(() => { if (replyTo) el?.focus(); });

  // Switching conversations: park the text of the old one, restore the new one.
  let lastKey: string | undefined;
  $effect(() => {
    const key = draftKey;
    if (key === lastKey) return;
    if (lastKey !== undefined && !editing) {
      drafts.set(lastKey, text);
      if (md) markdownDrafts.add(lastKey); else markdownDrafts.delete(lastKey);
    }
    lastKey = key;
    cmdAll = false;
    cmdAway = null;
    text = key ? (drafts.get(key) ?? "") : "";
    md = !!key && !!text ? markdownDrafts.has(key) : markdown;
    sel = null;
    queueMicrotask(() => { resize(); if (autofocus) el?.focus(); });
  });
  $effect(() => {
    if (!draftKey || editing) return;
    setDraft(draftKey, text, md);
  });
  // The drafts kept on the device came in after the field opened empty.
  $effect(() => {
    void draftsLoaded.n;
    untrack(() => {
      if (!draftKey || editing || text) return;
      const kept = drafts.get(draftKey);
      if (!kept) return;
      text = kept;
      md = markdownDrafts.has(draftKey);
      queueMicrotask(resize);
    });
  });

  // The format menu stands while a part of the field is selected. The
  // selection is kept here as well: a tap on the menu must not lose it.
  let sel = $state<{ a: number; b: number } | null>(null);
  function readSel() {
    if (!el || document.activeElement !== el) return;
    const a = el.selectionStart ?? 0;
    const b = el.selectionEnd ?? 0;
    sel = a === b ? null : { a: Math.min(a, b), b: Math.max(a, b) };
  }
  $effect(() => {
    document.addEventListener('selectionchange', readSel);
    return () => document.removeEventListener('selectionchange', readSel);
  });

  // The composer is glass (`backdrop-filter`): a fixed layer inside it is laid out against it, not the screen.
  function toBody(node: HTMLElement) {
    document.body.appendChild(node);
    return { destroy() { node.remove(); } };
  }

  // A computer: the commands are in the body of the page as the context menus — inside the conversation's
  // column the engine of Linux (WebKitGTK) blurs nothing under their glass. Fixed 8 over the composer, as wide as its field.
  function cmdsToBody(node: HTMLElement) {
    if (!touch) return toBody(node);
  }
  let cmdPlace = $state('');
  $effect(() => {
    if (touch || !cmdShown || !root) return;
    const el = root;
    const place = () => {
      const r = el.getBoundingClientRect();
      const cs = getComputedStyle(el);
      const l = parseFloat(cs.paddingLeft) || 0, rr = parseFloat(cs.paddingRight) || 0;
      cmdPlace = `left: ${r.left + l}px; width: ${r.width - l - rr}px; bottom: ${document.documentElement.clientHeight - r.top + 8}px`;
    };
    place();
    const ro = new ResizeObserver(place);
    ro.observe(el);
    window.addEventListener('resize', place);
    return () => { ro.disconnect(); window.removeEventListener('resize', place); };
  });

  /** The phone's format menu stands under the head of the chat: its bottom edge, read when the menu comes up. */
  function barTop(): string {
    const head = root?.closest('.window')?.querySelector('.head');
    const bottom = head?.getBoundingClientRect().bottom;
    return bottom ? `${Math.round(bottom + 8)}px` : 'calc(var(--sat, 0px) + 84px)';
  }

  /** The buttons of the format menu, with their shortcuts on a computer (`markOfKey`). */
  const MARKS = [
    { mark: 'bold', icon: 'bold', label: 'msg_fmt_bold', key: 'B' },
    { mark: 'italic', icon: 'italic', label: 'msg_fmt_italic', key: 'I' },
    { mark: 'strike', icon: 'strikethrough', label: 'msg_fmt_strike', key: 'Shift+X' },
    { mark: 'code', icon: 'code', label: 'msg_fmt_code', key: 'Shift+M' },
    { mark: 'quote', icon: 'quote', label: 'msg_fmt_quote', key: '' },
  ] as const satisfies readonly { mark: Mark; icon: string; label: string; key: string }[];
  const MOD = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform) ? '⌘' : 'Ctrl';

  /** A button of the menu, or its shortcut: the mark on the selected part; the message goes as Markdown. */
  function format(mark: Mark) {
    if (!el) return;
    const at = sel ?? { a: el.selectionStart ?? 0, b: el.selectionEnd ?? 0 };
    if (at.a === at.b) return;
    const r = applyMark(text, at.a, at.b, mark);
    text = r.text;
    md = true;
    sel = r.start === r.end ? null : { a: r.start, b: r.end };
    queueMicrotask(() => {
      if (!el) return;
      el.focus({ preventScroll: true });
      el.setSelectionRange(r.start, r.end);
      resize();
    });
  }

  function resize() {
    if (!el) return;
    el.style.height = 'auto';
    // The phone field grows to three lines, then scrolls.
    el.style.height = `${Math.min(el.scrollHeight, touch ? 82 : 180)}px`;
  }

  export function focus() { el?.focus(); }

  /** Words put back into the field (the bigger editor closed without sending them), in Markdown or not. */
  export function restore(value: string, asMarkdown: boolean) {
    text = value;
    md = value ? asMarkdown : markdown;
    sel = null;
    queueMicrotask(() => { resize(); if (!touch) el?.focus(); });
  }

  /** ⤢: the words go to the bigger editor, the field is emptied. */
  function expand() {
    const value = text;
    const asMarkdown = md;
    text = '';
    sel = null;
    emojiOpen = false;
    closeDock();
    queueMicrotask(resize);
    onexpand?.(value, asMarkdown);
  }

  export function insert(s: string) {
    if (!el) { text += s; return; }
    const a = el.selectionStart ?? text.length;
    const b = el.selectionEnd ?? text.length;
    text = text.slice(0, a) + s + text.slice(b);
    queueMicrotask(() => { el!.selectionStart = el!.selectionEnd = a + s.length; resize(); el!.focus(); });
  }

  /**
   * A send asked for while what is attached still loads (the file is being read, a video's frame is being taken):
   * it goes as soon as that is over. A tap a moment after a pick did nothing and said nothing (seen on Android:
   * a press within 0.3 s of «Добавить» was dropped).
   */
  let sendWaits = $state(false);
  /** A send asked for by the user: at once when it can go, kept while the attached loads. */
  function press() {
    if (pressed(attached, disabled || tooLong) === 'wait') { sendWaits = true; return; }
    void submit();
  }
  $effect(() => {
    if (!sendWaits) return;
    const now = kept(attached);
    if (now === 'wait') return;
    sendWaits = false;
    // Only what was waited for goes: the tray emptied meanwhile (a tile taken out, another chat) sends nothing.
    if (now === 'send') untrack(() => void submit());
  });

  // The field is cleared at once and never loses focus, so the keyboard
  // stays open between messages. A failed send puts the text back.
  async function submit() {
    if (!canSend) return;
    const value = text.trim();
    const wasEditing = !!editing;
    const fmt: TextFormat | null = md && value ? 'md' : null;
    text = '';
    sel = null;
    queueMicrotask(resize);
    try {
      await onsend(value, fmt);
    } catch {
      // A refused edit keeps its mode (the parent holds `editing`): its text comes back to it; a send that was
      // an edit and is not any longer (it was cancelled meanwhile) puts nothing back.
      if (restoresText(text, wasEditing, !!editing)) {
        text = value;
        md = fmt === 'md';
      }
      queueMicrotask(resize);
    }
  }

  /** A paste: text goes into the field as always; a picture or a file with no text is attached (media/clipboard.ts). */
  function onpaste(e: ClipboardEvent) {
    if (!onpastefiles || !canattach || editing || disabled) return;
    const take = classifyPaste(e.clipboardData);
    if (take.kind === 'files') { e.preventDefault(); onpastefiles(take.files); }
    else if (take.kind === 'native') { e.preventDefault(); onpasteclipboard?.(); }
  }

  // The phone: pictures a keyboard inserts (Gboard) come while the field is focused.
  function focused(on: boolean) {
    if (touch && onpastefiles) takePictures(on && canattach && !editing);
  }
  $effect(() => () => focused(false));

  /** Buttons next to the field act without taking the focus from it. */
  const keepFocus = (e: Event) => e.preventDefault();

  function onkeydown(e: KeyboardEvent) {
    if (cmdShown && !e.isComposing) {
      // ↑/↓ move, Enter (a computer's) or Tab picks, Esc puts the menu away.
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); moveCommand(e.key === 'ArrowDown' ? 1 : -1); return; }
      const c = cmdList[cmdAt];
      if (c && (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey && !touch))) { e.preventDefault(); pickCommand(c); return; }
      if (e.key === 'Escape') { e.preventDefault(); closeCommands(); return; }
    }
    const mark = touch ? null : markOfKey(e);
    if (mark && el && el.selectionStart !== el.selectionEnd) { e.preventDefault(); format(mark); }
    else if (e.key === 'Enter' && !e.shiftKey && !e.isComposing && !touch) { e.preventDefault(); press(); }
    else if (e.key === 'Escape' && (replyTo || editing)) { e.preventDefault(); oncancel(); }
    else if (e.key === "ArrowUp" && !text && !editing && oneditlast) { e.preventDefault(); oneditlast(); }
  }

  // A computer: a right click on a selected part opens the format menu at
  // the pointer, with Cut, Copy and Paste in place of the system's menu
  // (the design kit's); with nothing selected the system's menu stays.
  let fmtMenu = $state({ open: false, x: 0, y: 0 });
  /** The selected part the menu was opened on: the menu takes the focus, the field gets it back. */
  let menuAt: { a: number; b: number } | null = null;
  function oncontextmenu(e: MouseEvent) {
    if (!el || recording) return;
    const a = el.selectionStart ?? 0;
    const b = el.selectionEnd ?? 0;
    if (a === b) return;
    e.preventDefault();
    menuAt = { a: Math.min(a, b), b: Math.max(a, b) };
    fmtMenu = { open: true, x: e.clientX, y: e.clientY };
  }
  /** Back in the field with its selected part, then `run`: the browser's own editing, so Ctrl+Z undoes it. */
  function onSelection(run: () => void) {
    if (!el || !menuAt) return;
    el.focus({ preventScroll: true });
    el.setSelectionRange(menuAt.a, menuAt.b);
    sel = menuAt;
    run();
  }
  async function pasteText() {
    let s = '';
    try { s = await navigator.clipboard.readText(); } catch { /* the webview refused: Ctrl+V still works */ }
    if (!s || !el) return;
    onSelection(() => { if (!document.execCommand('insertText', false, s)) insert(s); });
  }
  const fmtItems = $derived<MenuEntry[]>([
    ...MARKS.map((m) => ({
      label: $t(m.label), icon: m.icon, shortcut: m.key ? `${MOD}+${m.key}` : undefined,
      onselect: () => onSelection(() => format(m.mark)),
    })),
    { type: 'separator' },
    { label: $t('msg_edit_cut'), shortcut: `${MOD}+X`, onselect: () => onSelection(() => document.execCommand('cut')) },
    { label: $t('common_copy'), icon: 'copy', shortcut: `${MOD}+C`, onselect: () => onSelection(() => document.execCommand('copy')) },
    { label: $t('msg_edit_paste'), icon: 'clipboard-paste', shortcut: `${MOD}+V`, onselect: () => void pasteText() },
  ]);
</script>

{#snippet emojiToggle()}
  <button class="tool" data-emoji-toggle tabindex="-1" {disabled} aria-expanded={dock === 'open'}
    onpointerdown={keepFocus} onmousedown={keepFocus} onclick={toggleEmoji} aria-label={dock === 'open' ? $t('msg_emoji_keyboard') : $t('msg_emoji_title')}>
    <Icon name={dock === 'open' ? 'keyboard' : 'smile'} size={18} />
  </button>
{/snippet}

{#snippet mdChip()}
  <span class="mdchip" title={$t('msg_fmt_md_on')}>
    <Icon name="file-code" size={13} /><span>Markdown</span>
    <button class="icon" tabindex="-1" onpointerdown={keepFocus} onmousedown={keepFocus} onclick={() => (md = false)} title={$t('msg_fmt_md_off')} aria-label={$t('msg_fmt_md_off')}>
      <Icon name="x" size={12} />
    </button>
  </span>
{/snippet}

{#snippet slashButton()}
  <button class="tool" class:on={cmdShown} tabindex="-1" {disabled} aria-expanded={cmdShown}
    onpointerdown={keepFocus} onmousedown={keepFocus} onclick={toggleCommands} title={$t('msg_bot_commands')} aria-label={$t('msg_bot_commands')}>
    <Icon name="slash" size={18} />
  </button>
{/snippet}

{#snippet expandButton()}
  <button class="tool expand" tabindex="-1" {disabled} onpointerdown={keepFocus} onmousedown={keepFocus} onclick={expand}
    title={$t('msg_composer_expand')} aria-label={$t('msg_composer_expand')}>
    <Icon name="maximize-2" size={18} />
  </button>
{/snippet}

{#snippet formatBar()}
  <div class="fmt" role="toolbar" aria-label={$t('msg_fmt_menu')}>
    {#each MARKS as m (m.mark)}
      {@const label = touch || !m.key ? $t(m.label) : `${$t(m.label)} (${MOD}+${m.key})`}
      <button class="fb" tabindex="-1" onpointerdown={keepFocus} onmousedown={keepFocus} onclick={() => format(m.mark)} title={label} aria-label={label}>
        <Icon name={m.icon} size={16} />
      </button>
    {/each}
    <span class="sep" aria-hidden="true"></span>
    <button class="fb word" class:on={md} tabindex="-1" aria-pressed={md} onpointerdown={keepFocus} onmousedown={keepFocus}
      onclick={() => (md = !md)} title={$t(md ? 'msg_fmt_md_off' : 'msg_fmt_md_on')}>Markdown</button>
  </div>
{/snippet}

{#snippet mainButton()}
  <!-- One button right of the field on every device (ui-unify 02): with nothing to send a tap switches voice and circle,
       a hold records the chosen one; words or a file make it the send. A computer reaches it with Tab. -->
  {#if canRecordNow}
    {@const sends = !!held && (heldLocked || heldPhase === "preview")}
    {#if hint && !held}<div class="hint" role="status">{$t(`msg_rec_hint_${hint}` as "msg_rec_hint_voice")}</div>{/if}
    <button class="send record" use:edgeHold class:holding={gesture.phase === "holding"} tabindex={touch ? -1 : undefined}
      style:transform={gesture.phase === "holding" ? `translate(${gesture.dx}px, ${gesture.dy}px) scale(1.45)` : undefined}
      onpointerdown={recDown} onpointermove={recMove} onpointerup={recUp} onpointercancel={recLost}
      onkeydown={recKeyDown} onkeyup={recKeyUp} onblur={touch ? undefined : recLost}
      onmousedown={keepFocus} oncontextmenu={keepFocus}
      title={touch || sends ? undefined : $t(mode === "circle" ? "msg_rec_hint_circle" : "msg_rec_hint_voice")}
      aria-label={sends ? $t('msg_composer_send') : $t(mode === "circle" ? "msg_rec_circle" : "msg_rec_voice")}>
      {#key sends ? "send" : mode}
        <span class="glyph"><Icon name={sends ? "send" : mode === "circle" ? "circle-video" : "mic"} size={18} /></span>
      {/key}
    </button>
  {:else}
    <button class="send" class:off={!canSend && !sendWaits} aria-disabled={!canSend} aria-busy={sendWaits} tabindex={touch ? -1 : undefined}
      onpointerdown={keepFocus} onmousedown={keepFocus} onclick={press}
      title={touch ? undefined : editing ? $t('common_save') : $t('msg_composer_send')} aria-label={editing ? $t('common_save') : $t('msg_composer_send')}>
      <Icon name={editing ? 'check' : 'send'} size={18} />
    </button>
  {/if}
{/snippet}

<div class="composer" class:docked={touch && !!dock} bind:this={root}>
  {#if editing || replyTo}
    <div class="context">
      <Icon name={editing ? 'pencil' : 'reply'} size={14} />
      {#if !editing && replyTo}
        {@const thumb = replyThumb({ text: readingOf(replyTo), deleted: replyTo.deleted, media: { ...mediaOf(replyTo) } })}
        {#if thumb}<img class="ctx-thumb" src={thumb} alt="" aria-hidden="true" />{/if}
      {/if}
      <span class="ctx-body">
        <span class="ctx-title">{editing ? $t('msg_composer_editing') : $t('msg_composer_reply_to', { name: replyTo!.direction === 'out' ? $t('msg_you') : peerTitle })}</span>
        <span class="ctx-text">{editing ? (editing.text ?? '') : replyLine({ text: readingOf(replyTo!), deleted: replyTo!.deleted, media: { ...mediaOf(replyTo!) } }, replyTo!.card?.label ?? null, $t)}</span>
      </span>
      <button class="icon" onpointerdown={keepFocus} onmousedown={keepFocus} onclick={oncancel} title={$t('common_back')}><Icon name="x" size={18} /></button>
    </div>
  {/if}
  {#if attachments}{@render attachments()}{/if}
  {#if cmdShown}
    <!-- The commands of the bot, over the composer: a tap, Enter or Tab puts one into the field. -->
    <div class="cmds" use:cmdsToBody style={cmdPlace} bind:this={cmdBox}>
      <div class="cmd-list" role="listbox" aria-label={$t('msg_bot_commands')}>
        {#each cmdList as c, i (c.name)}
          <button class="cmd" class:on={i === cmdAt} role="option" aria-selected={i === cmdAt} tabindex="-1"
            onpointerdown={keepFocus} onmousedown={keepFocus} onclick={() => pickCommand(c)}>
            <span class="cmd-name">/{c.name}</span>
            {#if c.about}<span class="cmd-about">{c.about}</span>{/if}
          </button>
        {/each}
      </div>
    </div>
  {/if}
  <!-- A computer: over the field. The phone has both at the top of the chat (below), so the field never moves. -->
  {#if !touch && (chip || (sel && !recording && !fmtMenu.open))}
    <div class="above">
      {#if chip}{@render mdChip()}{/if}
      {#if sel && !recording && !fmtMenu.open}{@render formatBar()}{/if}
    </div>
  {/if}
  <div class="row">
    {#if touch}
      {#if held}
        <TouchRecorder bind:this={heldEl} bind:phase={heldPhase} kind={held} locked={heldLocked} dx={gesture.dx} dy={gesture.dy}
          oncancel={endHeld} ondone={(c) => recorded(held!, c)} onerror={recordingFailed} />
      {/if}
        <!-- Stays in the page while a recording goes: taking the field away would close the keyboard.
             The order of every composer (ui-unify 08): the smile · the words · «/» · the bigger editor · attach. -->
        <div class="field" class:away={!!held}>
          {@render emojiToggle()}
          <!-- A tap on the field while the panel is open brings the keyboard back. -->
          <textarea
            bind:this={el} bind:value={text} rows="1" {disabled}
            placeholder={attached ? $t('msg_attach_caption') : (placeholder ?? $t('msg_composer_placeholder'))}
            oninput={() => { cmdAll = false; resize(); readSel(); }} {onkeydown} onselect={readSel} onkeyup={readSel} onpointerup={readSel} {onpaste} onfocus={() => focused(true)} onblur={() => { sel = null; focused(false); }}
            onpointerdown={() => { if (dock === 'open') { el?.removeAttribute('inputmode'); dock = 'tokb'; } }}
          ></textarea>
          {#if commands.length}{@render slashButton()}{/if}
          {#if onexpand}{@render expandButton()}{/if}
          {#if tools && !held}<div class="side-tools">{@render tools()}</div>{/if}
        </div>
      {@render mainButton()}
    {:else if recording === "voice"}
      <RecorderBar oncancel={() => (recording = null)} ondone={(c) => recorded("voice", c)} onerror={recordingFailed} />
    {:else}
    <!-- The order of every composer (ui-unify 08): the smile · the words · «/» · «MD» · the bigger editor · attach, then the main button
         (voice or circle, send once there is something to send). In a narrow pane the field with the smile is the first line. -->
    <div class="dfield">
      {#if emojiOpen}
        <EmojiPicker onpick={(e) => { insert(e); usageStore.used(e); }} onclose={() => (emojiOpen = false)} />
      {/if}
      <button class="tool emoji" class:on={emojiOpen} data-emoji-toggle tabindex="-1" {disabled}
        onpointerdown={keepFocus} onmousedown={keepFocus} onclick={() => (emojiOpen = !emojiOpen)} title={$t("msg_emoji_title")}>
        <Icon name="smile" size={18} />
      </button>
      <textarea
        bind:this={el} bind:value={text} rows="1" {disabled}
        placeholder={attached ? $t('msg_attach_caption') : (placeholder ?? $t('msg_composer_placeholder'))}
        oninput={() => { cmdAll = false; resize(); readSel(); }} {onkeydown} onselect={readSel} onkeyup={readSel} onmouseup={readSel} {onpaste} {oncontextmenu} onblur={() => (sel = null)}
      ></textarea>
    </div>
    {#if commands.length}{@render slashButton()}{/if}
    {#if markdown}
      <button class="tool mdtag" class:on={md} tabindex="-1" aria-pressed={md} {disabled} onpointerdown={keepFocus} onmousedown={keepFocus}
        onclick={() => (md = !md)} title={$t(md ? 'msg_fmt_md_off' : 'msg_fmt_md_on')}>MD</button>
    {/if}
    {#if onexpand}{@render expandButton()}{/if}
    {#if tools}{@render tools()}{/if}
    {@render mainButton()}
    {/if}
  </div>
  <!-- The phone: the menu and the chip at the top of the chat, under its head, over the conversation: clear of the
       system's own menu over the selection and of the keyboard, and the field does not move when they come or go. -->
  {#if touch && !held && (sel || chip)}
    <div class="fmt-top" use:toBody style:top={barTop()}>
      {#if sel}{@render formatBar()}{/if}
      {#if chip}{@render mdChip()}{/if}
    </div>
  {/if}
  {#if tooLong}<div class="error-msg">{$t('msg_composer_too_long')}</div>{/if}
  {#if recError}<div class="error-msg">{$t(`msg_rec_err_${recError}` as "msg_rec_err_denied")}</div>{/if}
  {#if touch && dock}
    <div class="dock" class:glide class:ios={IOS} style:height={dockCss}>
      <div class="dock-panel">
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="grip" onpointerdown={gripDown} onpointermove={gripMove} onpointerup={gripUp} onpointercancel={gripUp}>
        <button class="grab" tabindex="-1" onclick={(e) => e.preventDefault()} aria-label={expanded ? $t('msg_emoji_collapse') : $t('msg_emoji_expand')}></button>
        <button class="fold" tabindex="-1" onpointerdown={(e) => { e.preventDefault(); e.stopPropagation(); }} onclick={fold} aria-label={$t('msg_emoji_collapse')} title={$t('msg_emoji_collapse')}>
          <Icon name="chevron-down" size={20} />
        </button>
      </div>
      <EmojiPicker variant="dock" onpick={(e) => { insert(e); usageStore.used(e); }} onerase={erase} />
      </div>
    </div>
  {/if}
</div>

{#if recording === "circle"}
  <CircleRecorder oncancel={() => (recording = null)} ondone={(c) => recorded("circle", c)} onerror={recordingFailed} />
{/if}

{#if !touch}
  {#snippet fmtHead()}{$t('msg_fmt_menu')}{/snippet}
  <ContextMenu bind:open={fmtMenu.open} x={fmtMenu.x} y={fmtMenu.y} items={fmtItems} header={fmtHead} onclose={() => (fmtMenu.open = false)} />
{/if}

<style>
  /* The field under the conversation's column: as wide (720) and in the middle; 52 high, its buttons 40 with icons 18. */
  .composer { position: relative; background: transparent; padding: 0 var(--sp-3) var(--sp-3); display: flex; flex-direction: column; gap: var(--sp-2); width: 100%; max-width: calc(720px + 2 * var(--sp-3)); margin-inline: auto; box-sizing: border-box; }
  .row {
    padding: 6px; border-radius: var(--radius-bar);
    background: var(--pane-strong); border: 1px solid var(--pane-strong-border); box-shadow: var(--pane-highlight), var(--pane-shadow);
  }
  .row:focus-within { border-color: var(--accent-border); }
  /* A computer: the field begins with the smile, and the emoji panel opens over it, its left edge on the field's. */
  .dfield { position: relative; flex: 1; min-width: 0; display: flex; align-items: flex-end; }
  .dfield textarea { flex: 1; min-width: 0; }
  .dfield :global(.picker) { left: 0; right: auto; bottom: calc(100% + 14px); }
  /* The commands of the bot: glass over the conversation as the context menus (.context-menu), 8 over the
     field (a computer: fixed in the body, placed by cmdPlace); six rows on a computer (44, the gaps 1, the padding 4), the rest scroll inside. */
  .cmds {
    position: fixed; z-index: var(--z-popover);
    background: var(--glass-bg); border: 1px solid var(--glass-border); border-radius: var(--radius-md);
    box-shadow: var(--glass-highlight);
    -webkit-backdrop-filter: var(--glass-filter); backdrop-filter: var(--glass-filter);
    animation: menu-in var(--dur-fast) var(--ease) both;
  }
  /* The shadow (16 down, 40 wide) ends at the menu's bottom edge: none of it falls on the field. Its own layer:
     a clip-path on the glass itself takes its blur away in WebKit. */
  .cmds::before {
    content: ''; position: absolute; inset: -1px; z-index: -1; border-radius: inherit; pointer-events: none;
    box-shadow: var(--shadow-lg); clip-path: inset(-64px -64px 0 -64px);
  }
  /* One grid for the menu: the column of the commands as wide as the longest of them, so every description
     begins on one line. The bar is the app's own (base.css). */
  .cmd-list {
    display: grid; grid-template-columns: max-content minmax(0, 1fr); align-content: start; gap: 1px var(--sp-3);
    max-height: calc(6 * 44px + 5px + 8px); overflow-y: auto; padding: 4px;
    border-radius: calc(var(--radius-md) - 1px);
  }
  /* A row as the row of a menu (.menu-item): grey under the pointer; the one chosen by the arrows (Enter's) grey with the keyboard's ring too — the pointer does not move it. */
  .cmd {
    grid-column: 1 / -1; display: grid; grid-template-columns: subgrid; align-items: center; min-height: 44px; padding: var(--sp-1) var(--sp-3);
    border: none; border-radius: var(--radius-sm); background: transparent; color: var(--text);
    font: inherit; font-size: var(--fs-base); text-align: left; cursor: pointer;
  }
  .cmd:hover { background: var(--surface-hover); }
  .cmd.on { background: var(--surface-hover); box-shadow: inset 0 0 0 1.5px var(--focus-ring); }
  /* The command in mono, the words beside it quieter. */
  .cmd-name { grid-column: 1; min-width: 80px; font-family: var(--font-mono); font-weight: var(--fw-medium); color: var(--text); }
  .cmd-about { grid-column: 2; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-2); font-size: var(--fs-sm); }
  @keyframes menu-in { from { opacity: 0; transform: translateY(4px); } }
  @media (prefers-reduced-motion: reduce) { .cmds { animation: none; } }
  /* «MD» beside the field where Markdown is the rule: lit while the words are Markdown. */
  .tool.mdtag { width: auto; min-width: 34px; height: 24px; margin-bottom: 8px; padding: 0 7px; border-radius: var(--radius-pill); font: inherit; font-size: var(--fs-xs); font-weight: var(--fw-bold); color: var(--text-3); border: 1px solid var(--border-2); }
  .tool.mdtag.on { color: var(--accent-text-2); background: var(--accent-tint); border-color: transparent; }
  .context { display: flex; align-items: center; gap: var(--sp-2); padding: 4px 8px; border-left: 2px solid var(--accent); background: var(--surface-2); border-radius: var(--radius-xs); color: var(--accent-text-2); }
  .ctx-thumb { flex: 0 0 auto; width: 32px; height: 32px; object-fit: cover; border-radius: var(--radius-xs); background: var(--surface-3); }
  .ctx-body { display: flex; flex-direction: column; min-width: 0; flex: 1; }
  .ctx-title { font-size: var(--fs-xs); font-weight: var(--fw-bold); }
  .ctx-text { font-size: var(--fs-xs); color: var(--text-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .row { display: flex; align-items: flex-end; gap: var(--sp-2); }
  textarea {
    flex: 1; resize: none; font: inherit; font-size: var(--fs-body); line-height: var(--lh-body); color: var(--text);
    background: none; border: none; border-radius: 0; padding: 9px 8px;
    max-height: 180px; min-height: 40px;
  }
  textarea:focus { outline: none; box-shadow: none; }
  textarea:disabled { opacity: 0.45; }
  .send {
    width: 40px; height: 40px; flex-shrink: 0; border: none; border-radius: 50%; cursor: pointer;
    background: var(--accent-grad); color: var(--on-accent); display: inline-flex; align-items: center; justify-content: center;
    transition: filter var(--dur-fast) var(--ease), opacity var(--dur-fast) var(--ease);
  }
  .send:hover:not(.off) { filter: brightness(1.1); }
  .send.off { opacity: 0.35; cursor: default; }
  /* The keyboard's ring outside the button: its size and place stay. */
  .send:focus-visible { outline: 2px solid var(--focus-ring); outline-offset: 2px; }
  /* The main button with nothing to send, phone and computer alike (ui-unify 02). */
  .record { position: relative; z-index: 3; touch-action: none; -webkit-touch-callout: none; user-select: none; -webkit-user-select: none; box-shadow: var(--shadow-accent); transition: transform var(--dur-fast) var(--ease); }
  .record.holding { transition: none; }
  .record.holding::after { content: ""; position: absolute; inset: -8px; z-index: -1; border-radius: 50%; background: var(--accent); opacity: 0.22; animation: halo 1.3s ease-in-out infinite; }
  .glyph { display: inline-flex; animation: swap var(--dur-base) var(--ease); }
  /* Its right edge on the button's: the row has no padding on the right. */
  .hint {
    position: absolute; right: 0; bottom: calc(100% + var(--sp-2)); z-index: 2; max-width: calc(100% - var(--sp-4));
    padding: 7px 12px; border-radius: var(--radius); background: var(--glass-bg); border: 1px solid var(--glass-border); box-shadow: var(--glass-highlight), var(--shadow-lg);
    -webkit-backdrop-filter: var(--glass-filter); backdrop-filter: var(--glass-filter);
    font-size: var(--fs-xs); font-weight: var(--fw-semibold); color: var(--text); white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  }
  .tool { width: 40px; height: 40px; flex-shrink: 0; border: none; border-radius: 50%; background: none; color: var(--text-soft); display: inline-flex; align-items: center; justify-content: center; cursor: pointer; }
  .tool:hover:not(:disabled) { color: var(--text); background: var(--surface-hover); }
  .tool.on { color: var(--accent-text-2); background: var(--accent-tint); }
  .tool:disabled { opacity: 0.45; cursor: default; }
  .icon { border: none; background: none; color: var(--text-3); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; flex-shrink: 0; width: 36px; height: 36px; padding: 0; border-radius: var(--radius); }
  .icon:hover { color: var(--text); background: var(--surface-3); }
  /* Over the field: the chip of Markdown, and on a computer the format menu of a selection. */
  .above { display: flex; align-items: center; gap: var(--sp-2); flex-wrap: wrap; min-height: 28px; }
  .mdchip {
    display: inline-flex; align-items: center; gap: 5px; height: 26px; padding: 0 2px 0 9px; border-radius: var(--radius-pill);
    background: var(--accent-tint); color: var(--accent-text-2); font-size: var(--fs-xs); font-weight: var(--fw-semibold);
  }
  .mdchip .icon { width: 18px; height: 18px; border-radius: 50%; color: inherit; }
  .fmt {
    display: inline-flex; align-items: center; gap: 2px; padding: 3px; align-self: flex-start;
    border-radius: var(--radius); background: var(--pane-strong); border: 1px solid var(--pane-strong-border); box-shadow: var(--pane-highlight), var(--pane-shadow);
  }
  .fb {
    height: 30px; min-width: 32px; padding: 0 7px; border: none; border-radius: var(--radius-sm); background: none; cursor: pointer;
    color: var(--text-soft); display: inline-flex; align-items: center; justify-content: center; font: inherit; font-size: var(--fs-xs); font-weight: var(--fw-semibold);
  }
  .fb:hover { color: var(--text); background: var(--surface-hover); }
  .fb.on { color: var(--accent-text-2); background: var(--accent-tint); }
  .sep { width: 1px; height: 18px; margin: 0 3px; background: var(--border-2); }
  /* The emoji panel in the place of the keyboard: the composer's whole width, down to the screen's edge. */
  .composer.docked { padding-bottom: 0; }
  .dock {
    display: flex; flex-direction: column;
    /* Under the row without the column's gap, edge to edge. */
    margin: calc(-1 * var(--sp-2)) calc(-1 * var(--sp-2)) 0;
    padding-top: 10px;
    overflow: hidden;
  }
  /* The panel itself, 10 under the row like the keyboard. */
  .dock-panel {
    flex: 1; min-height: 0; display: flex; flex-direction: column;
    background: var(--surface);
    border-top: 1px solid var(--border);
    border-radius: var(--radius-card) var(--radius-card) 0 0;
    overflow: hidden;
  }
  .dock.glide { transition: height var(--dur-drawer) var(--ease-drawer); }
  /* The iPhone: the time and curve of the phone frame's move to the keyboard (MobileFrame .msg-m.ios). */
  .dock.glide.ios { transition: height 260ms cubic-bezier(0.38, 0.7, 0.125, 1); }
  /* The grip of a sheet (36×4), and the fold button at its end. */
  .grip { position: relative; display: flex; justify-content: center; align-items: center; flex-shrink: 0; height: 28px; touch-action: none; }
  .grab { width: 64px; height: 28px; padding: 0; border: 0; background: none; display: flex; align-items: center; justify-content: center; }
  .grab::before { content: ''; width: 36px; height: 4px; border-radius: var(--radius-pill); background: var(--border-2); }
  .fold { position: absolute; right: var(--sp-2); top: 50%; transform: translateY(-50%); width: 36px; height: 28px; padding: 0; border: 0; border-radius: var(--radius); background: none; color: var(--text-soft); display: inline-flex; align-items: center; justify-content: center; }
  .fold:active { background: var(--surface-hover); color: var(--text); }
  .dock :global(.picker.docked) { flex: 1; min-height: 0; height: auto; border-top: 0; }
  .dock :global(.picker.docked .body) { padding-bottom: calc(8px + var(--sab, 0px)); }
  @media (prefers-reduced-motion: reduce) { .dock.glide { transition: none; } }
  /* The phone: a glass bar over the conversation; the field holds its own buttons and stays one line high until the text needs more. */
  @media (pointer: coarse) {
    .composer { padding: var(--sp-1) var(--sp-2) calc(10px + var(--sab, 0px)); }
    .row {
      border-radius: var(--radius-bar);
      -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
    }
    .context { background: color-mix(in srgb, var(--m-field, var(--surface-2)) 65%, transparent); border-radius: var(--radius-sm); padding: 6px 8px; }
    .field {
      flex: 1; min-width: 0; display: flex; align-items: flex-end; min-height: 40px; border-radius: var(--radius-pill);
      background: none;
      border: 1px solid transparent;
      --attach-w: 40px; --attach-h: 40px;
    }
    .field:focus-within { border-color: transparent; }
    /* The attach, the last button in the field. */
    .side-tools { flex: none; display: flex; align-items: flex-end; min-height: 40px; --attach-w: 40px; --attach-h: 40px; }
    .field.away { position: absolute; width: 1px; height: 1px; min-height: 0; overflow: hidden; opacity: 0; pointer-events: none; border: none; }
    .field textarea { min-width: 0; border: none; border-radius: 0; background: none; font-size: var(--fs-md); line-height: var(--lh-snug); padding: 8px 2px; min-height: 38px; max-height: 82px; }
    /* The field shows the focus, not the text inside it. */
    .field textarea:focus { outline: none; box-shadow: none; }
    .field textarea::placeholder { white-space: nowrap; }
    /* The same space between the words and the buttons on both sides of them. */
    .field .tool { width: 40px; height: 40px; margin-left: 2px; }
    .field .tool[data-emoji-toggle] { margin-left: 0; margin-right: 2px; }
    /* A finger's rows, the width of the bar: five of them, no higher than 45% of the screen over the keyboard. */
    .cmds { position: absolute; z-index: 20; left: var(--sp-2); right: var(--sp-2); bottom: calc(100% + 8px); }
    .cmd-list { max-height: min(calc(5 * 52px + 4px + 8px), calc(45vh - 2px)); }
    .cmd { min-height: 52px; }
    /* Over the conversation, under its head; in the body of the page, so no glass of the composer holds it. */
    .fmt-top {
      position: fixed; left: 50%; z-index: 30; transform: translateX(-50%); max-width: calc(100vw - 2 * var(--sp-2));
      display: flex; flex-direction: column; align-items: center; gap: 6px;
      animation: drop var(--dur-fast) var(--ease);
    }
    /* Over the conversation: glass like the head, so it reads over any bubble. */
    .fmt-top .mdchip {
      height: 30px; padding-left: 11px; border: 1px solid var(--pane-strong-border);
      background: color-mix(in srgb, var(--accent-tint) 55%, var(--pane-strong)); box-shadow: var(--pane-highlight), var(--pane-shadow);
      -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
    }
    .fmt-top .mdchip .icon { width: 24px; height: 24px; }
    .fmt { align-self: center; border-radius: var(--radius-bar); -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter); }
    .fb { height: 36px; min-width: 40px; }
    .fb:hover { color: var(--text-soft); background: none; }
    .fb:active { color: var(--text); background: var(--surface-hover); }
    .fb.on, .fb.on:hover { color: var(--accent-text-2); background: var(--accent-tint); }
    .send { width: 40px; height: 40px; }
  }
  @keyframes halo { 50% { transform: scale(1.18); opacity: 0.1; } }
  @keyframes drop { from { opacity: 0; margin-top: -6px; } }
  @keyframes swap { from { transform: rotate(-70deg) scale(0.4); opacity: 0; } }
  @media (prefers-reduced-motion: reduce) { .glyph, .record.holding::after, .fmt-top { animation: none; } }
  /*
   * A computer, a narrow pane (the page of a post beside a channel's feed): with its buttons in one row (attach,
   * Markdown, the bigger editor, the main button) the field would be left a few letters wide. It takes the
   * whole first line, the buttons go under it, send at the right.
   */
  @media not (pointer: coarse) {
    .composer { container-type: inline-size; }
    @container (max-width: 440px) {
      .row { flex-wrap: wrap; row-gap: 2px; }
      .dfield { flex: 1 1 100%; order: -1; }
      .row > .send { margin-left: auto; }
    }
  }
  /*
   * A chat, a channel and the comments of a post (ROO-297) alike, mockups c7.js: one pill 48 — the smile, the words, the
   * buttons, attach last (ui-unify 08) — and beside it the round main button 48. The pill is drawn under the row's buttons,
   * up to the send; the send keeps its states.
   */
  .composer .row {
    position: relative; isolation: isolate; gap: 2px; padding: var(--sp-1) 0 var(--sp-1) var(--sp-1);
    border: none; border-radius: 0; background: none; box-shadow: none; -webkit-backdrop-filter: none; backdrop-filter: none;
  }
  /* The pill is glass on a computer as on a phone: the blur on the pseudo-element, which holds no fixed layer
     (on .row itself it would hold the field's fixed layers to the row). */
  .composer .row::before {
    content: ''; position: absolute; z-index: -1; inset: 0 calc(48px + var(--sp-2)) 0 0; pointer-events: none;
    border-radius: var(--radius-bar); background: var(--pane-strong); border: 1px solid var(--pane-strong-border);
    box-shadow: var(--pane-highlight), var(--pane-shadow);
    -webkit-backdrop-filter: var(--pane-filter); backdrop-filter: var(--pane-filter);
  }
  .composer .row:focus-within::before { border-color: var(--accent-border); }
  .composer .row > :global(.attach) { width: 40px; height: 40px; }
  .composer .row > .send { width: 48px; height: 48px; margin: calc(-1 * var(--sp-1)) 0 calc(-1 * var(--sp-1)) var(--sp-3); }
  @media not (pointer: coarse) {
    @container (max-width: 440px) {
      .composer .row > .send { margin-left: auto; }
    }
  }
</style>
