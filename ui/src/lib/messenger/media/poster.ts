// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A frame of a video the composer sends: what the other side sees before
// it fetches the file. Taken here because the webview decodes video and the
// runtime does not; the runtime writes it anew as a small JPEG.

import type { MessengerPoster } from '../api';

/** The longer side of the frame handed over; the runtime makes it smaller still. */
const SIDE = 480;

/** Where in the video the frame is taken: a little after the start, past a black first frame. */
export function frameTime(duration: number): number {
  return Math.min(1, Math.max(0.1, (Number.isFinite(duration) ? duration : 0) / 10));
}

/**
 * How long a video plays, whole milliseconds, as its `<video>` tells it in
 * seconds; `undefined` when it does not (a stream, a file it cannot read).
 */
export function durationMs(seconds: number): number | undefined {
  return Number.isFinite(seconds) && seconds > 0 ? Math.round(seconds * 1000) : undefined;
}

/** A frame as a picture the composer can show. */
export function posterUrl(p: MessengerPoster): string {
  return `data:image/jpeg;base64,${p.jpeg}`;
}

/**
 * A frame of the video the webview reads at `url` (the app's server on the
 * loopback, as `messenger_media_import` gave it), with how long the video
 * plays when the webview tells it; `null` when it cannot read or draw it in time.
 *
 * The element stays out of the page, and its loading is started by hand
 * (`load()`) and waited for until a frame is there (`loadeddata`) before it
 * is moved to the moment drawn: WebKit of iOS, given only `src`, reads the
 * metadata and suspends, and a seek made then never ends (seen in WKWebView:
 * «loadstart, suspend, loadedmetadata, seeking», then nothing). Started so,
 * the same element in no page gives the frame there, and the other engines
 * (Android's WebView, WebKitGTK, WebView2, macOS) take the same order; an
 * element put into the page would add nothing that this does not, and could
 * be seen or left behind. `side`: the longer side of the frame at most.
 */
export function videoPoster(url: string, timeoutMs = 5000, side = SIDE): Promise<MessengerPoster | null> {
  return new Promise((resolve) => {
    const video = document.createElement('video');
    let done = false;
    let sought = false;
    const finish = (p: MessengerPoster | null) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      video.onerror = video.onloadeddata = video.onseeked = null;
      video.removeAttribute('src');
      video.load();
      resolve(p);
    };
    const timer = setTimeout(() => finish(null), timeoutMs);
    const draw = () => {
      if (done) return;
      try {
        const w = video.videoWidth;
        const h = video.videoHeight;
        if (!w || !h) return finish(null);
        const k = Math.min(1, side / Math.max(w, h));
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(w * k));
        canvas.height = Math.max(1, Math.round(h * k));
        canvas.getContext('2d')?.drawImage(video, 0, 0, canvas.width, canvas.height);
        const url = canvas.toDataURL('image/jpeg', 0.8);
        const jpeg = url.startsWith('data:image/jpeg') ? url.slice(url.indexOf(',') + 1) : '';
        const ms = durationMs(video.duration);
        finish(jpeg ? { jpeg, width: w, height: h, ...(ms ? { duration_ms: ms } : {}) } : null);
      } catch {
        finish(null);
      }
    };
    /** To the moment drawn, once a frame is there; already there (a seek to where it stands fires nothing in some engines): drawn at once. */
    const seek = () => {
      if (done || sought) return;
      sought = true;
      const at = frameTime(video.duration);
      if (Math.abs(video.currentTime - at) < 0.001) return draw();
      try {
        video.currentTime = at;
      } catch {
        return draw();
      }
      // A seek the engine did not start (it stands there already): nothing will say it ended.
      if (!video.seeking) draw();
    };
    video.muted = true;
    video.playsInline = true;
    video.preload = 'auto';
    // The file comes from another origin: drawn without this, the canvas could not be read.
    video.crossOrigin = 'anonymous';
    video.onerror = () => finish(null);
    video.onloadeddata = seek;
    video.onseeked = draw;
    video.src = url;
    video.load();
  });
}
