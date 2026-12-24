<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Attachments sent by one action, in one bubble: pictures and videos as a
  mosaic, files as a list. A picture sent alone is drawn here too, as a
  picture. Each attachment stays a message of its own: the menu, the
  status and the transfer belong to the one that was pressed. Reactions
  belong to the album: they are kept on its last part (`reactionTarget`),
  whichever part the menu was opened on, and shown under the whole.
-->
<script lang="ts">
  import { countKey, locale, t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import MediaBubble from '../media/MediaBubble.svelte';
  import { transferStore } from '../media/transferStore.svelte';
  import MessageContent from '../content/MessageContent.svelte';
  import { mosaic, rowHeight } from '../content/mosaic';
  import { mediaFamily } from '../content/timeline';
  import type { AlbumVariant } from '../content/types';
  import { clock } from '../shared/time';
  import { longpress } from '../shared/longpress';
  import { swipeReply } from '../shared/swipe-reply';
  import type { MessengerMessage } from '../api';
  import { logSendFailure, sendFailureKey } from './send-failure';
  import { lateAt, shownStatus, worstOf } from './delivery';
  import Reactions from './Reactions.svelte';
  import HoverActions from './HoverActions.svelte';
  import { pressedPart, reactionTarget } from './quick-reactions';

  interface Props {
    messages: MessengerMessage[];
    variant: AlbumVariant;
    first: boolean;
    last: boolean;
    /** Chats of many: name of whoever wrote. */
    author?: string | null;
    authorTint?: string;
    highlighted?: string | null;
    onmenu: (e: MouseEvent, m: MessengerMessage) => void;
    onretry: (m: MessengerMessage) => void;
    /** A reaction was refused: the window explains why. */
    onreacterror?: (e: unknown) => void;
    /** Answer it (a swipe to the left on a touch screen); absent where it cannot be answered. */
    onreply?: () => void;
    /** A computer: the buttons of a hovered message; `react` absent where one cannot react. */
    actions?: { react?: (anchor: HTMLElement) => void; forward?: () => void; more: (anchor: HTMLElement) => void };
    /** Its menu is open. */
    selected?: boolean;
    /** What the search of the conversation asked: the words it found are marked. */
    mark?: string;
  }
  let { messages, variant, first, last, author = null, authorTint = 'inherit', highlighted = null, onmenu, onretry, onreacterror, onreply, actions, selected = false, mark = '' }: Props = $props();

  const head = $derived(messages[0]);
  const tail = $derived(messages[messages.length - 1]);
  /** The part the album's reactions are kept on. */
  const reacted = $derived(reactionTarget(head, messages));
  const out = $derived(head.direction === 'out');
  /** Forwarded: the parts of one album are forwarded together, with one name. */
  const fwd = $derived(messages.find((m) => m.fwd)?.fwd ?? null);
  const captions = $derived(messages.filter((m) => m.text?.trim()));
  const failed = $derived(messages.filter((m) => m.status === 'failed'));
  // The backend's own words go to the log; the button says it in the UI's language.
  $effect(() => {
    for (const f of failed) logSendFailure(f.id, f.failure_reason);
  });
  const edited = $derived(messages.some((m) => m.edited_at));
  const pictures = $derived(messages.filter((m) => mediaFamily(m) === 'visual'));
  const files = $derived(messages.filter((m) => mediaFamily(m) !== 'visual'));
  const rows = $derived(mosaic(pictures));
  /** What the viewer pages through: the album's pictures and videos, in their order. */
  const pictureIds = $derived(pictures.map((m) => m.id));
  /** Pictures without words: the time sits on the last picture. */
  const overlay = $derived(variant === 'visual' && captions.length === 0);
  // Parts on their way are shown as sent for a moment (`delivery`); one
  // timer moves the album to the clock when the last of them is late.
  let now = $state(Date.now() / 1000);
  const late = $derived(Math.max(0, ...messages.filter((m) => m.status === 'queued').map(lateAt)));
  $effect(() => {
    if (!late) return;
    const at = Date.now() / 1000;
    now = at;
    if (late <= at) return;
    const timer = setTimeout(() => (now = Date.now() / 1000), (late - at) * 1000 + 50);
    return () => clearTimeout(timer);
  });
  /** The worst of what the parts are in. */
  const status = $derived(worstOf(messages.map((m) => shownStatus(m, now))));
  const statusIcon = $derived(status === 'sent' ? 'check' : status === 'delivered' || status === 'read' ? 'check-check' : status === 'failed' ? 'alert-triangle' : status === 'uploading' ? 'upload' : 'clock');

  /** A part on its way up: its placeholder says so, or its transfer does. */
  const sending = (m: MessengerMessage) => {
    const live = transferStore.get(m.id);
    return m.status === 'uploading' || (live?.direction === 'up' && ['queued', 'running', 'waiting_retry'].includes(live.status));
  };
  /** Not stored yet: on its way, paused, or failed before it left. */
  const notYet = (m: MessengerMessage) => sending(m) || m.status === 'paused' || (m.status === 'failed' && m.id.startsWith('local:'));
  /** While parts of an album of mine go up: how many of them are there already. */
  const uploaded = $derived(out && messages.length > 1 && messages.some(sending) ? { k: messages.filter((m) => !notYet(m)).length, n: messages.length } : null);

  // The whole bubble opens the menu, not only its tiles. A tile or a
  // caption names its part; the rest of the bubble opens the menu of the
  // part with the words, if any, else of the last part.
  const partAt = (t: EventTarget | null) => {
    const el = t instanceof Element ? t.closest('[data-mid],[data-part]') : null;
    return pressedPart(messages, el?.getAttribute('data-mid') ?? el?.getAttribute('data-part'), captions[0] ?? tail);
  };
  const press = {
    onpress: (p: { x: number; y: number; target: EventTarget | null }) =>
      onmenu(new MouseEvent('contextmenu', { clientX: p.x, clientY: p.y }), partAt(p.target)),
  };
</script>

{#snippet meta(onPicture: boolean, inline = false)}
  <span class="meta" class:on-picture={onPicture} class:inline>
    {#if edited}<span>{$t('msg_message_edited')}</span>{/if}
    <span>{clock(tail.created_at)}</span>
    {#if out}<span class="status {status}" title={$t(`msg_status_${status}` as 'msg_status_sent')}><Icon name={statusIcon} size={12} /></span>{/if}
  </span>
{/snippet}

<div class="line" class:out class:first class:last class:selected class:highlighted={messages.some((m) => m.id === highlighted)} use:swipeReply={{ onreply }}>
  <div class="brow">
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="bubble on-glass {variant}" class:failed={failed.length > 0} class:bare={overlay && !author && !fwd}
    oncontextmenu={(e) => onmenu(e, partAt(e.target))} use:longpress={press}>
    {#if author}<span class="author" style="color: {authorTint}">{author}</span>{/if}
    {#if fwd}<span class="fwd">{fwd.name ? $t('msg_fwd_from', { name: fwd.name }) : $t('msg_fwd_from_nameless')}</span>{/if}

    {#if pictures.length}
      <div class="mosaic" aria-label={messages.length > 1 ? $t('msg_album_n', { n: String(messages.length) }) : undefined}>
        {#each rows as row, r (r)}
          {@const h = rowHeight(row.length, rows.length)}
          <div class="row" style={h ? `height:${h}px` : ''}>
            {#each row as m (m.id)}
              <div class="cell" data-mid={m.id}>
                <MediaBubble message={m} variant="tile" fit={h ? 'cover' : 'natural'} album={pictureIds} small={row.length > 1} />
              </div>
            {/each}
          </div>
        {/each}
        {#if overlay}{@render meta(true)}{/if}
      </div>
    {/if}
    {#if files.length}
      <div class="cards" class:under={pictures.length > 0}>
        {#each files as m (m.id)}
          <div class="card-cell" data-mid={m.id}><MediaBubble message={m} variant="card" /></div>
        {/each}
      </div>
    {/if}

    {#if uploaded}
      <div class="uploaded" aria-live="polite">
        <Icon name="upload" size={11} />{$t(countKey('msg_xfer_album', uploaded.n, $locale), { k: String(uploaded.k), n: String(uploaded.n) })}
      </div>
    {/if}
    <!-- The time at the end of the last line of the words (mockups c7.js), else on a line of its own. -->
    {#each captions as m, i (m.id)}<div class="caption" data-part={m.id}><MessageContent text={m.text ?? ''} rich={m.rich} highlight={mark} />{#if !overlay && i === captions.length - 1}{@render meta(false, true)}{/if}</div>{/each}
    {#if !overlay && captions.length === 0}{@render meta(false)}{/if}
  </div>
    {#if actions && !tail.deleted}<HoverActions {onreply} {actions} {selected} />{/if}
  </div>
  <!-- Reactions hang under the bubble, on its side, as under a single message. -->
  {#if !reacted.deleted && reacted.reactions?.length}<div class="reactions"><Reactions message={reacted} onerror={onreacterror} onadd={actions?.react} /></div>{/if}
  {#each failed.filter((m) => out && !m.deleted && !m.id.startsWith('local:')) as m (m.id)}
    <button class="btn btn-ghost btn-sm retry" onclick={() => onretry(m)} title={$t(sendFailureKey(m.failure_reason))}>
      <Icon name="arrow-forward-up" size={16} />{$t('common_retry')}
    </button>
  {/each}
</div>

<style>

  /* A computer: the actions of the hovered message beside its bubble (after it, before it for mine). */
  .brow { display: flex; align-items: center; gap: var(--sp-1); width: 100%; min-width: 0; }
  .line.out .brow { flex-direction: row-reverse; }
  /* The message whose menu is open. */
  .line.selected { background: var(--accent-bg); }
  .line { position: relative; display: flex; flex-direction: column; align-items: flex-start; padding: 1px 0; border-radius: var(--radius-bar); transition: background 0.6s var(--ease); }
  .line.out { align-items: flex-end; }
  /* Runs of one author are groups (mockups c7.js): 2 between, 16 between runs. */
  .line.first { margin-top: calc(var(--sp-4) - 2px); }
  .line.highlighted { background: var(--accent-tint); }
  .bubble {
    --r: var(--radius-bubble); --r-joined: var(--radius-badge); --r-tail: var(--radius-badge);
    max-width: min(420px, 78%); background: var(--bubble-in-bg); color: var(--text); border: 1px solid var(--bubble-in-border);
    border-radius: var(--r); display: flex; flex-direction: column; gap: 4px; overflow: hidden;
  }
  /* Every album is as wide as the mosaic it holds, pictures or files. */
  .bubble.visual, .bubble.mixed { width: min(420px, 78%); padding: 3px; }
  .bubble.files { position: relative; width: min(420px, 78%); padding: var(--sp-3); --file-meta: 60px; }
  .bubble.files > .meta:not(.inline) { position: absolute; right: var(--sp-3); bottom: var(--sp-3); padding: 0; }
  /* Words under a line take the width: the time goes under them. */
  .bubble.files:has(:global(.err), :global(.card-fail), :global(.foreign), .uploaded) { --file-meta: 0px; }
  .bubble.files:has(:global(.err), :global(.card-fail), :global(.foreign), .uploaded) > .meta:not(.inline) { position: static; }
  /* The time is on the last line only. */
  .bubble.files .card-cell:not(:last-child) { --file-meta: 0px; }
  /* Several files: one list, the time under it. */
  .bubble.files:has(.cards > .card-cell + .card-cell) { --file-meta: 0px; padding-bottom: var(--sp-2); }
  .bubble.files:has(.cards > .card-cell + .card-cell) > .meta:not(.inline) { position: static; margin-top: 6px; }
  .bubble.mixed .cards { padding: var(--sp-1) var(--sp-2); }
  /* A run of one author: the corners that touch the next bubble are small. */
  .line:not(.first) .bubble { border-top-left-radius: var(--r-joined); }
  /* The corner on the author's side at the bottom is always the small one: it points at the author. */
  .line .bubble { border-bottom-left-radius: var(--r-tail); }
  .line.out .bubble { background: var(--bubble-out-bg); border-color: var(--bubble-out-border); color: var(--bubble-out-text); border-top-left-radius: var(--r); border-bottom-left-radius: var(--r); }
  .line.out:not(.first) .bubble { border-top-right-radius: var(--r-joined); }
  .line.out .bubble { border-bottom-right-radius: var(--r-tail); }
  .bubble.failed { border-color: var(--danger-border); }
  .author { font-size: var(--fs-sm); font-weight: var(--fw-bold); line-height: var(--lh-tight); padding: var(--sp-1) var(--sp-2) 2px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  /* Forwarded: whose it was, over the pictures. */
  .fwd { font-size: var(--fs-xs); font-style: italic; color: var(--text-2); line-height: var(--lh-snug); padding: var(--sp-1) var(--sp-2) 2px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .line.out .fwd { color: var(--bubble-out-meta); }
  .author + .fwd { padding-top: 0; }

  .mosaic { position: relative; display: flex; flex-direction: column; gap: 2px; border-radius: calc(var(--r) - 3px); overflow: hidden; }
  .row { display: flex; gap: 2px; min-height: 0; }
  .cell { flex: 1 1 0; min-width: 0; display: flex; }

  .cards { display: flex; flex-direction: column; gap: var(--sp-2); }
  .card-cell { min-width: 0; }
  /* Several files one list in the bubble's tone, a line between rows (as a contact card's links). */
  .cards:has(> .card-cell + .card-cell) { gap: 0; border-radius: var(--radius-md); overflow: hidden; background: var(--bubble-tone, var(--surface-2)); }
  .cards:has(> .card-cell + .card-cell) > .card-cell { padding: var(--sp-2) var(--sp-3); }
  .cards:has(> .card-cell + .card-cell) > .card-cell + .card-cell { box-shadow: inset 0 1px 0 color-mix(in srgb, currentColor 10%, transparent); }

  .caption { padding: 0 var(--sp-2) var(--sp-1); }
  .caption::after { content: ''; display: block; clear: both; }
  .uploaded { display: flex; align-items: center; gap: 4px; padding: 0 8px; font-size: var(--fs-xs); color: var(--text-3); }
  .reactions { margin-top: var(--sp-1); max-width: min(420px, 78%); }
  .meta { display: inline-flex; align-items: center; gap: var(--sp-1); align-self: flex-end; font-size: var(--fs-xs); font-variant-numeric: tabular-nums; color: var(--text-2); line-height: var(--lh-icon); padding: 0 8px 5px; white-space: nowrap; }
  .line.out .meta:not(.on-picture) { color: var(--bubble-out-meta); }
  /* After the words: a float takes the room left on their last line, or a line of its own at the right. */
  .meta.inline { float: right; margin-left: var(--sp-3); padding: 0; box-sizing: border-box; height: calc(var(--fs-body) * var(--lh-body)); align-items: flex-end; padding-bottom: var(--sp-1); }
  .meta.on-picture {
    position: absolute; right: 6px; bottom: 6px; padding: 3px 7px; border-radius: var(--radius-pill);
    background: rgba(0, 0, 0, 0.5); color: #fff; pointer-events: none;
  }
  .status { display: inline-flex; }
  .status.sent, .status.delivered { color: var(--accent-text-2); }
  .status.read { color: var(--accent-text); }
  .meta.on-picture .status { color: #fff; }
  .status.failed { color: var(--danger-text); }
  /* The way to send it again, as in a toast and under a single message (T8-06). */
  .retry { gap: var(--sp-1); margin-top: var(--sp-1); color: var(--text); }
  @media (pointer: coarse) {
    .bubble { -webkit-touch-callout: none; }
    /* As wide as on a computer at most (a tablet), the bubble's share of a phone. */
    .bubble.visual, .bubble.mixed { width: min(420px, 86%); max-width: 86%; }
    .bubble.files { width: min(420px, 86%); max-width: 86%; }
    .line { touch-action: pan-y; }
  }
</style>
