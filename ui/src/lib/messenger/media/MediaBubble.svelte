<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The attachment of one message: upload or download state, preview for
  what a webview renders passively, a file card for everything else.
  Shared by DMs and, later, groups.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { t, locale, localeTag } from '$lib/core/i18n';
  import { saveAs as saveToPlace } from '$lib/core/ui/saveAs';
  import { mediaTitle } from '../push/wording';
  import Icon from '$lib/core/Icon.svelte';
  import { NOT_PREPARED, isTauriHost, mediaOf, messengerApi, type MessengerMessage, type MessengerTransferProgress, type TransferStatus as Status } from '../api';
  import { bytes, fileIcon, saveFilters } from '../shared/format';
  import { mediaErrorText } from './errors';
  import { bubblePhase } from './phase';
  import { fetching, handOutcome, startFetch } from './fetch';
  import { transferStore } from './transferStore.svelte';
  import TransferStatus from './TransferStatus.svelte';
  import FileLine from './FileLine.svelte';
  import VoicePlayer from './VoicePlayer.svelte';
  import { viewer } from './viewer.svelte';
  import { playback } from './playback.svelte';
  import { NO_POSTER, playableUrl, showFirstFrame } from './blob-url';
  import { phoneFrame, phoneFrames } from './phoneFrame';
  import { saveName } from './saveName';
  import { whenNear } from './nearView';
  import { tileUrls, urlKey } from './tileUrls';

  interface Props {
    message: MessengerMessage;
    /**
     * `bubble`: the attachment with its file line (files, recordings, a picture in a reply).
     * `tile`: only the picture, filling its place in an album; `cover` crops it to the place,
     * `natural` keeps its proportions (a picture alone).
     * `card`: a file in an album, a line of its list.
     */
    variant?: 'bubble' | 'tile' | 'card';
    fit?: 'cover' | 'natural';
    /** The ids of the album's pictures and videos, in order: the viewer pages through them. */
    album?: string[];
    /** The picture stands beside others (a row of an album, a grid): it is shown from a smaller copy than a picture alone. */
    small?: boolean;
  }
  let { message: m, variant = 'bubble', fit = 'cover', album, small = false }: Props = $props();

  const media = $derived(mediaOf(m));
  const out = $derived(m.direction === 'out');
  const live = $derived(transferStore.get(m.id));
  let src = $state<string | null>(null);
  /** A picture's own file, for the viewer: the tile shows a copy made for showing when the picture is large. */
  let fullSrc = $state<string | null>(null);
  let local = $state<string | null>(null);
  /** A call to fetch the file has not answered yet. It answers at once; the transfer it starts is followed by its row. */
  let asking = $state(false);
  /** A fetch is asked for or under way: a second one is not started, and the mark of a gone file waits. */
  const busy = $derived(asking || fetching(live));
  /** A fetch asked for by hand that started: the last event of its row when it was asked, until it ends. */
  let byHand = $state<{ since: MessengerTransferProgress | null } | null>(null);
  let error = $state('');
  let previewFailed = $state(false);
  /** The file is on a server only its sender named: it waits for the user's word, and says why. */
  let foreign = $state(false);
  /** `src` is the file itself, read by the webview from the app's server, not a copy in memory. */
  let fromFile = false;
  /** The file could not be read that way: a copy in memory instead, when it is small enough. */
  let fileFailed = false;
  /** The address of the file was asked once more after it failed: the app's
   *  server may listen on another port since (an iPhone took its socket while
   *  the app was away, media_server.rs). */
  let fileAskedAgain = false;
  /** The preview the message carries, until the picture or the video itself is shown. */
  const thumbSrc = $derived(media?.thumb ? `data:image/jpeg;base64,${media.thumb}` : null);
  /** A frame the phone drew of a video here that came with no preview (Android, phoneFrame.ts). */
  let frame = $state<string | null>(null);
  /** What stands for a video until it plays: its preview, else the phone's frame. */
  const posterSrc = $derived(thumbSrc ?? frame);
  /** A blob url made here, to give back when the bubble goes. */
  let owned: string | null = null;
  /** What the bubble is drawn in: a picture or a video takes its file when this comes near what is seen (nearView.ts). */
  let host = $state<HTMLElement | null>(null);
  /** It came near: until then a picture or a video neither reads its file nor fetches it. */
  let near = false;
  /** `src` was taken from the addresses kept (tileUrls.ts), not asked of the core just now. */
  let fromKept = false;
  /** The picture of the tile is drawn: the preview the message carries stays under it until then. */
  let painted = $state(false);

  /** One word for the whole component. */
  const phase = $derived(bubblePhase({ out, status: m.status, id: m.id }, !!(local || media?.local_path), live, !!media?.gone));
  /** The file's storage period ended on the server: a calm mark, a tap tries once more. */
  const goneText = $derived($t('msg_media_gone'));
  const uploading = $derived(phase === 'uploading' || phase === 'upload_paused' || phase === 'upload_failed');
  const moving = $derived(phase === 'uploading' || phase === 'downloading');

  /**
   * The transfer shown: its last event, or, for an upload nothing live
   * tells of yet, what its message says. `null` when the file is here, or
   * elsewhere and nothing fetches it.
   */
  const shown = $derived.by((): MessengerTransferProgress | null => {
    if (phase === 'here' || phase === 'remote' || phase === 'gone') return null;
    if (live) return live;
    if (!uploading || !media) return null;
    const status: Status = phase === 'upload_paused' ? 'paused' : phase === 'upload_failed' ? 'failed' : 'queued';
    return {
      transfer_id: media.transfer_id ?? '', message_id: m.id, chat_id: m.chat_id, direction: 'up', status,
      done_bytes: 0, total_bytes: media.size, failure_reason: m.failure_reason, local_path: media.local_path ?? null,
      stage: 'queued', chunks_done: 0, chunks_total: 0, chunk_size: 0, rate_bps: 0, eta_secs: null, retry_at_ms: null,
      attempt: 0, file_name: media.name, mime: media.mime, ...NOT_PREPARED,
    };
  });
  /** A video of mine that could not be compressed goes as it is: said quietly beside its size while it goes. */
  const note = $derived(uploading && media?.uncompressed ? $t('msg_video_not_compressed') : '');
  const failed = $derived(shown?.status === 'failed');

  // A failure told by a call is old news once the transfer goes on (an
  // automatic retry, the network back) or the file is here.
  $effect(() => {
    const status = live?.status;
    if (status === 'queued' || status === 'running' || status === 'waiting_retry' || status === 'done' || phase === 'here') error = '';
  });

  const previewable = $derived(!!media && media.kind !== "file" && media.size <= 24 * 1024 * 1024 && !previewFailed);

  /** A steady colour per file for the place a picture will take. */
  const hue = $derived.by(() => {
    const s = media?.name ?? m.id;
    let h = 0;
    for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0;
    return h % 360;
  });

  /** The place a picture or a video alone takes, before it is shown and after: its own proportions (the tile's 120–360 in height keep it within reason). */
  const ratio = $derived(media?.dim && media.dim[0] > 0 && media.dim[1] > 0 ? media.dim[0] / media.dim[1] : 4 / 3);

  /** What pressing a tile or a card does: look or open, or fetch. A transfer has its own buttons. */
  function press() {
    if (phase === 'here') { if (src && (media?.kind === 'image' || media?.kind === 'video')) view(); else open(); return; }
    if (!shown) download(true);
  }

  /** The one manual try a gone file gets from a tap. */
  function tryGone() {
    if (!busy) download(true);
  }

  let circle = $state<HTMLVideoElement | null>(null);
  let circlePlaying = $state(false);
  /** The user asked for the sound; the silent first frame is not that. */
  let circleWanted = false;
  // My own circle is on the device before it is uploaded: it is shown at once.
  const circleShown = $derived(media?.kind === "circle" && !!src && (phase === "here" || uploading));
  $effect(() => { if (playback.current !== m.id && circlePlaying) circle?.pause(); });

  function toggleCircle() {
    if (!circle) return;
    if (circlePlaying) { circleWanted = false; circle.pause(); return; }
    circleWanted = true;
    circle.muted = false;
    playback.current = m.id;
    circle.currentTime = circle.ended ? 0 : circle.currentTime;
    circle.play().catch(() => {});
  }

  /** What the viewer shows of this message, once it is here. */
  const viewable = $derived(media && src && phase === 'here' && (media.kind === 'image' || media.kind === 'video')
    ? { messageId: m.id, kind: media.kind, src: (media.kind === 'image' ? fullSrc : null) ?? src, name: media.name, size: media.size, poster: media.kind === 'video' ? posterSrc : null } : null);
  // The viewer pages to this part of the album while it is here.
  $effect(() => {
    const it = viewable;
    if (!it) return;
    viewer.here.set(it.messageId, it);
    return () => { if (viewer.here.get(it.messageId) === it) viewer.here.delete(it.messageId); };
  });

  // A video here with no preview: the phone draws a frame of it (Android).
  $effect(() => {
    if (!phoneFrames || media?.kind !== 'video' || thumbSrc || frame || phase !== 'here') return;
    const id = m.id;
    let live = true;
    void phoneFrame(id).then((url) => { if (live && url) frame = url; });
    return () => { live = false; };
  });

  function view() {
    if (viewable) viewer.open(viewable, album);
  }

  function explain(e: unknown): string {
    return mediaErrorText(e, (key) => $t(key));
  }

  /** A recording's failure in words: its ring alone has no room for them. */
  const recordingFailure = $derived(failed && (media?.kind === 'voice' || circleShown) ? explain(shown?.failure_reason || 'err.unknown') : '');

  async function loadPreview() {
    if (src || !media || !near) return;
    // A picture or a video is read from the file by the webview itself:
    // a video seeks however large it is. A large picture is shown from a
    // copy made for showing (the runtime makes it once, a few at a time),
    // smaller where it stands beside others: an album of camera photos
    // drawn from its files was decoded whole, every one, for its tiles.
    // The viewer opens the file itself. The addresses are kept: drawn
    // again, the picture stands without asking.
    if (isTauriHost && !fileFailed && (media.kind === 'image' || media.kind === 'video')) {
      const picture = media.kind === 'image';
      const key = urlKey(m.id, picture && small);
      const known = tileUrls.get(key);
      if (known) { fromFile = true; fromKept = true; fullSrc = known.full; src = known.src; return; }
      try {
        const full = picture ? messengerApi.media.url(m.id).catch(() => null) : null;
        const url = await messengerApi.media.url(m.id, picture, picture && small);
        if (url) {
          fromFile = true; fromKept = false; src = url;
          void Promise.resolve(full).then((f) => { if (picture) fullSrc = f; tileUrls.set(key, { src: url, full: f }); });
          return;
        }
      } catch { /* the copy in memory below */ }
    }
    if (!previewable) return;
    try {
      const url = await messengerApi.media.dataUrl(m.id);
      // Sound and video play from a blob, never from `data:` (blob-url.ts).
      if (url && media?.kind !== 'image') { owned = playableUrl(url); src = owned; }
      else src = url;
    } catch { previewFailed = true; }
  }

  function previewBroken() {
    if (fromFile) {
      const failedUrl = src;
      const picture = media?.kind === 'image';
      const key = urlKey(m.id, picture && small);
      tileUrls.drop(key);
      fromFile = false; src = null; painted = false;
      // An address kept from before answers no more (the app's server forgot the name): asked anew, as the first time.
      if (fromKept) { fromKept = false; loadPreview(); return; }
      if (!fileAskedAgain) {
        fileAskedAgain = true;
        void messengerApi.media.url(m.id, picture, picture && small).catch(() => null).then((url) => {
          if (url && url !== failedUrl) { fromFile = true; src = url; return; }
          fileFailed = true; loadPreview();
        });
        return;
      }
      fileFailed = true; loadPreview(); return;
    }
    previewFailed = true; src = null;
  }

  async function download(manual: boolean) {
    if (busy) return;
    asking = true; error = '';
    const since = live;
    const next = await startFetch(() => messengerApi.media.download(m.id, manual), manual).finally(() => { asking = false; });
    if (next.kind === 'here') { local = next.path; await loadPreview(); }
    else if (next.kind === 'started') { if (manual) byHand = { since }; }
    else if (next.kind === 'not_started') { if (!manual) foreign = await messengerApi.media.foreignServer(m.id).catch(() => false); }
    else if (next.kind === 'refused') error = explain(next.error);
  }

  // A fetch asked for by hand that failed says why, as its call did when it
  // lasted the whole transfer: from its row, once the row tells its end.
  $effect(() => {
    if (!byHand) return;
    const outcome = handOutcome(byHand.since, live);
    if (outcome === null) return;
    byHand = null;
    if (outcome) error = explain(outcome);
  });

  async function act(fn: () => Promise<unknown>) {
    error = '';
    try { await fn(); } catch (e) { error = explain(e); }
  }

  async function open() {
    await act(() => messengerApi.media.open(m.id));
  }

  async function saveAs() {
    if (!isTauriHost || !media) return;
    await act(async () => {
      const name = saveName(media.name, media.kind);
      await saveToPlace({ defaultPath: name, filters: saveFilters(name, $t('msg_media_all_files')) },
        (dest) => messengerApi.media.saveAs(m.id, dest));
    });
  }

  // A download that finished while we were watching.
  $effect(() => {
    if (live?.direction === 'down' && live.status === 'done' && live.local_path && !local) {
      local = live.local_path;
      loadPreview();
    }
  });

  onMount(() => {
    const start = () => {
      near = true;
      transferStore.hydrate(m.id).catch(() => {});
      const here = local || media?.local_path;
      if (here) { local = here; loadPreview(); }
      // Mine from another device is fetched as what others send is.
      else if (!m.id.startsWith('local:') && !media?.gone) download(false);
    };
    // A picture or a video waits until it is near what is seen; a file, a recording start at once.
    const visual = media?.kind === 'image' || media?.kind === 'video';
    const undo = visual ? whenNear(host, start) : (start(), () => {});
    return () => { undo(); if (owned?.startsWith('blob:')) URL.revokeObjectURL(owned); };
  });
</script>

{#snippet openMark()}
  <button class="file-mark" onclick={press} oncontextmenu={(e) => e.preventDefault()} aria-label={$t('msg_media_open')} title={$t('msg_media_open')}>
    <Icon name={media?.kind === 'audio' ? 'mic' : media?.kind === 'circle' ? 'video' : media ? fileIcon(media.name, media.mime) : 'file'} size={18} />
  </button>
{/snippet}
<!-- DS-STUB: media that is no longer kept on the server — the design system has no pattern for it; a neutral mark (the dark circle of a tile, the file mark of a line) with the words «File no longer available», no red -->
{#snippet goneMark()}
  <button class="file-mark gone-mark" onclick={tryGone} oncontextmenu={(e) => e.preventDefault()} disabled={busy} aria-label={goneText} title={goneText}>
    <Icon name="cloud-off" size={18} />
  </button>
{/snippet}
{#snippet goneLine()}
  {#if media}<FileLine name={mediaTitle(media.kind, media.name, $t)} title={media.name} sub={goneText} mark={goneMark} />{/if}
{/snippet}
{#snippet saveBtn()}
  <button class="act" onclick={saveAs} aria-label={$t('msg_media_save_as')} title={$t('msg_media_save_as')}><Icon name="save" size={18} /></button>
{/snippet}

{#snippet foreignNote()}
  {#if foreign && phase === 'remote'}
    <span class="foreign" title={$t('msg_media_foreign_server_hint')}><Icon name="alert-triangle" size={11} />{$t('msg_media_foreign_server')}</span>
  {/if}
{/snippet}

{#snippet status(look: 'compact' | 'line', overlay = false)}
  {#if media}
    <TransferStatus p={shown} {look} {overlay} title={media.name} name={mediaTitle(media.kind, media.name, $t)} size={media.size} chunks={media.chunks} messageId={m.id} {busy} {note}
      ondownload={() => download(true)} />
  {/if}
{/snippet}

{#if media && variant === 'card'}
  <div class="card-file" class:failed={failed || !!error} bind:this={host}>
    {#if phase === 'here'}<FileLine name={mediaTitle(media.kind, media.name, $t)} title={media.name} sub={bytes(media.size, localeTag($locale))} mark={openMark} right={isTauriHost ? saveBtn : undefined} />
    {:else if phase === 'gone'}{@render goneLine()}
    {:else}{@render status('line')}{@render foreignNote()}{/if}
    {#if error}<span class="card-fail" title={error}><Icon name="alert-triangle" size={11} />{error}</span>{/if}
  </div>
{:else if media && variant === 'tile'}
  <div class="tile kind-{media.kind}" class:natural={fit === 'natural'} class:sized={!!media.dim} class:shown={(phase === 'here' || uploading) && !!src} style="--h:{hue}; --ar:{ratio}" bind:this={host}>
    <!-- The file on this device shows while it goes up too, as it will once sent. -->
    {#if (phase === 'here' || uploading) && src && media.kind === 'image'}
      <img {src} alt={media.name} decoding="async" onload={() => (painted = true)} onerror={previewBroken} />
      <!-- Until the picture is drawn its preview stays over its place: no empty tile in between. -->
      {#if thumbSrc && !painted}<img class="blur" src={thumbSrc} alt="" aria-hidden="true" />{/if}
    {:else if (phase === 'here' || uploading) && src && media.kind === 'video'}
      <!-- svelte-ignore a11y_media_has_caption -->
      <!-- A frame a little after the start stands for the video; the preview the message carries until then (Android draws none by itself). -->
      <video src="{src}#t=0.1" poster={posterSrc ?? NO_POSTER} muted playsinline preload="metadata" onerror={previewBroken}></video>
    {:else}
      {#if thumbSrc}<img class="blur" src={thumbSrc} alt="" aria-hidden="true" />{/if}
      <!-- The picture speaks for itself, once it has a place: only a video says what it is. -->
      {#if media.kind === 'video' || !thumbSrc}<span class="placeholder-name">{mediaTitle(media.kind, media.name, $t)}</span>{/if}
    {/if}

    {#if phase === 'gone'}
      <button class="hit" onclick={tryGone} oncontextmenu={(e) => e.preventDefault()} disabled={busy} aria-label={goneText} title={goneText}></button>
    {:else if phase === 'here' || !shown}
      <button class="hit" onclick={press} oncontextmenu={(e) => e.preventDefault()}
        aria-label={phase === 'here' ? $t('msg_media_open') : $t('msg_media_download')} title={media.name}></button>
    {/if}

    {#if phase === 'here' && src && media.kind === 'video'}
      <span class="center" aria-hidden="true"><Icon name="play" size={20} /></span>
    {:else if phase === 'here' && !src}
      <span class="center" aria-hidden="true"><Icon name={media.kind === 'video' ? 'video' : 'image'} size={18} /></span>
    {:else if phase === 'gone'}
      <!-- DS-STUB: media no longer kept on the server — the centre mark of a tile with the cloud-off icon, as the play mark of a video; no red, no ring -->
      <span class="center gone" aria-hidden="true"><Icon name="cloud-off" size={18} /></span>
    {:else if phase !== 'here'}
      {@render status('compact', true)}
    {/if}
    {#if foreign && phase === 'remote'}<span class="foreign-tag">{@render foreignNote()}</span>{/if}
    {#if error}<span class="bad" title={error}><Icon name="alert-triangle" size={12} /></span>{/if}
  </div>
{:else if media}
  <div class="media kind-{media.kind}" class:out bind:this={host}>
    {#if media.kind === "voice"}
      <div class="voice-row" class:with-status={!!shown}>
        {#if phase === 'gone'}
          <span class="gone-voice">{@render goneMark()}<span class="gone-text">{goneText}</span></span>
        {:else}
        <VoicePlayer id={m.id} {src} durationMs={media.duration_ms ?? 0} waveform={media.waveform ?? []} {out} busy={busy || moving}
          onneed={() => download(true)} />
        {/if}
        {#if shown}{@render status('compact')}{/if}
      </div>
    {:else if circleShown}
      <div class="circle-wrap">
        <button class="circle" onclick={toggleCircle} aria-label={circlePlaying ? $t("msg_media_pause") : $t("msg_voice_play")}>
          <!-- svelte-ignore a11y_media_has_caption -->
          <video bind:this={circle} {src} poster={NO_POSTER} playsinline preload="auto"
            onloadeddata={() => { if (circle) showFirstFrame(circle, () => circleWanted); }}
            onplay={() => (circlePlaying = !circle?.muted)} onpause={() => (circlePlaying = false)} onended={() => { circlePlaying = false; circleWanted = false; }}></video>
          {#if !circlePlaying && !shown}<span class="circle-play"><Icon name="play" size={26} /></span>{/if}
        </button>
        {#if shown}{@render status('compact', true)}{/if}
      </div>
    {:else if phase === "here" && src && media.kind === "image"}
      <button class="thumb" onclick={view} title={$t("msg_media_open")}>
        <img {src} alt={media.name} decoding="async" onerror={previewBroken} />
      </button>
    {:else if phase === 'here' && src && media.kind === 'video'}
      <!-- svelte-ignore a11y_media_has_caption -->
      <video class="player" {src} poster={posterSrc ?? NO_POSTER} controls preload="metadata" playsinline></video>
    {:else if phase === 'here' && src && media.kind === 'audio'}
      <audio class="audio" {src} controls preload="metadata"></audio>
    {/if}

    {#if media.kind !== "voice" && !circleShown}
    {#if phase === 'here'}<FileLine name={mediaTitle(media.kind, media.name, $t)} title={media.name} sub={bytes(media.size, localeTag($locale))} mark={openMark} right={isTauriHost ? saveBtn : undefined} />
    {:else if phase === 'gone'}{@render goneLine()}
    {:else}{@render status('line')}{@render foreignNote()}{/if}
    {/if}

    {#if recordingFailure}<div class="fail">{recordingFailure}</div>{/if}
    {#if error}<div class="fail">{error}</div>{/if}
  </div>
{/if}

<style>
  /* A server only the sender named: a quiet word under the file, the reason in its title. */
  .foreign { display: inline-flex; align-items: center; gap: 4px; font-size: var(--fs-xs); color: var(--text-3); }
  .foreign-tag { position: absolute; left: 6px; bottom: 6px; z-index: 1; pointer-events: none; padding: 1px 6px; border-radius: var(--radius-badge); background: rgba(0, 0, 0, 0.55); }
  .foreign-tag .foreign { color: #fff; }
  .media { display: flex; flex-direction: column; gap: 6px; min-width: 0; }
  .media.kind-circle, .media.kind-voice { min-width: 0; }
  /* A file in an album: a line of its list, as a file alone. */
  .card-file { min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .card-fail { display: flex; align-items: flex-start; gap: 3px; font-size: var(--fs-xs); color: var(--danger-text); line-height: var(--lh-snug); overflow-wrap: anywhere; }
  /* The mark of a file that is here: it opens the file. */
  .file-mark {
    width: 44px; height: 44px; border: none; padding: 0; border-radius: 50%; cursor: pointer; display: inline-flex; align-items: center; justify-content: center;
    background: var(--accent-bg); color: var(--accent-text-2);
  }
  .file-mark:hover { color: var(--text); }
  /* A file that is gone: a muted mark, not the accent one; nothing to wait for. */
  .gone-mark { background: var(--surface-3); color: var(--text-3); }
  .gone-mark:disabled { cursor: default; }
  .gone-voice { display: inline-flex; align-items: center; gap: var(--sp-3); min-width: 0; }
  .gone-text { font-size: var(--fs-xs); color: var(--text-3); overflow-wrap: anywhere; }
  /* A place in an album. Nothing here is text to select: it is a picture or the promise of one. */
  .tile {
    position: relative; width: 100%; height: 100%; overflow: hidden; background-color: hsl(var(--h) 38% 72%);
    background-image: repeating-linear-gradient(135deg, rgba(255, 255, 255, 0.16) 0 1px, transparent 1px 14px);
  }
  :global([data-theme='dark']) .tile:not(.shown) { background-color: hsl(var(--h) 24% 30%); }
  :global([data-theme='dark']) .placeholder-name { color: rgba(255, 255, 255, 0.6); }
  .tile.shown { background: var(--surface-3); }
  .tile img, .tile video { display: block; width: 100%; height: 100%; object-fit: cover; }
  .tile img.blur { position: absolute; inset: 0; filter: blur(8px); transform: scale(1.08); }
  .tile.natural { height: auto; min-height: 120px; }
  .tile.natural img, .tile.natural video { height: auto; max-height: 360px; object-fit: contain; }
  .tile.natural:not(.shown) { aspect-ratio: var(--ar, 4 / 3); }
  /* Its size known, the tile is the same box before the picture comes and after: nothing in the conversation moves when it is drawn. */
  .tile.natural.sized { aspect-ratio: var(--ar); max-height: 360px; }
  .tile.natural.sized img:not(.blur), .tile.natural.sized video { height: 100%; max-height: none; }
  .placeholder-name {
    position: absolute; left: 8px; bottom: 7px; right: 8px; font-family: var(--font-mono); font-size: var(--fs-xs);
    color: rgba(0, 0, 0, 0.55); overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  }
  .hit { position: absolute; inset: 0; border: none; padding: 0; margin: 0; background: none; cursor: pointer; }
  .tile.shown .hit { cursor: zoom-in; }
  .center {
    position: absolute; left: 50%; top: 50%; width: 40px; height: 40px; margin: -20px 0 0 -20px; border-radius: 50%;
    display: flex; align-items: center; justify-content: center; background: rgba(0, 0, 0, 0.45); color: #fff; pointer-events: none;
  }
  .hit:disabled { cursor: default; }
  .bad {
    position: absolute; top: 6px; right: 6px; width: 20px; height: 20px; border-radius: 50%; display: flex; align-items: center;
    justify-content: center; background: var(--danger-bg); color: var(--danger-text); pointer-events: none;
  }
  .thumb { border: none; padding: 0; background: none; cursor: zoom-in; border-radius: calc(var(--radius-bubble) - 3px); overflow: hidden; display: block; }
  .thumb img { display: block; max-width: 100%; max-height: 320px; object-fit: contain; border-radius: calc(var(--radius-bubble) - 3px); background: var(--surface-3); }
  .voice-row { display: flex; align-items: center; gap: var(--sp-2); min-width: 0; }
  /* The player gives up width to the status beside it: a narrow screen holds both. */
  .voice-row.with-status :global(.voice) { min-width: 0; flex: 1 1 auto; }
  .circle-wrap { position: relative; width: 220px; height: 220px; max-width: 100%; }
  .circle { position: relative; width: 220px; height: 220px; max-width: 100%; border: none; padding: 0; border-radius: 50%; overflow: hidden; background: #000; cursor: pointer; }
  .circle video { width: 100%; height: 100%; object-fit: cover; display: block; }
  .circle-play { position: absolute; inset: 0; display: flex; align-items: center; justify-content: center; color: #fff; background: rgba(0, 0, 0, 0.28); }
  .player { max-width: 100%; max-height: 320px; border-radius: calc(var(--radius-bubble) - 3px); background: #000; }
  .audio { width: 100%; height: 36px; }
  .act { position: relative; border: none; background: none; color: var(--text-3); cursor: pointer; display: inline-flex; align-items: center; justify-content: center; flex-shrink: 0; width: 36px; height: 36px; padding: 0; border-radius: var(--radius); }
  .act::before { content: ''; position: absolute; inset: -10px -8px; }
  .act:hover:not(:disabled) { color: var(--text); }
  .fail { font-size: var(--fs-xs); color: var(--danger-text); }
</style>
