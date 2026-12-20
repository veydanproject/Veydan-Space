// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// A video of a post or a comment before it plays: a frame with a play
// badge and its length, never the player's black box. The frame is the
// preview the sender took (`thumb` of its descriptor); a video sent
// without one (before senders took it) that is on this device already
// gets a frame taken here once, kept while the app runs.

import { posterUrl, videoPoster } from '$lib/messenger/seams/shared';

/** `0:07`, `12:05`, `1:02:03`: the length of a video in its badge. */
export function videoLength(ms: number): string {
  const all = Math.max(0, Math.round(ms / 1000));
  const h = Math.floor(all / 3600);
  const m = Math.floor((all % 3600) / 60);
  const s = String(all % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`;
}

/** How large the frame of a video is drawn alone: its proportions within `side`×`side` (16:9 when unknown). */
export function frameBox(dim: [number, number] | undefined, side = 420): { width: number; ratio: string } {
  const [w, h] = dim && dim[0] > 0 && dim[1] > 0 ? dim : [16, 9];
  return { width: Math.round(Math.min(side, (side * w) / h)), ratio: `${w} / ${h}` };
}

/** A frame taken here: a picture to show and, as the video told it, its length. */
export interface Frame {
  src: string;
  durationMs: number | null;
}

/** The frames taken while the app runs, by the file; a video that gave none is not asked again. */
export class FrameCache {
  private kept = new Map<string, Frame | null>();
  private flights = new Map<string, Promise<Frame | null>>();

  constructor(private max = 64) {}

  /** What is known of a file: a frame, `null` when none can be taken, `undefined` when not tried. */
  peek(key: string): Frame | null | undefined {
    return this.kept.get(key);
  }

  /** The frame of a file, taken once for everyone who asks meanwhile. */
  take(key: string, grab: () => Promise<Frame | null>): Promise<Frame | null> {
    if (this.kept.has(key)) return Promise.resolve(this.kept.get(key) ?? null);
    let flight = this.flights.get(key);
    if (!flight) {
      flight = grab()
        .catch(() => null)
        .then((f) => {
          this.kept.set(key, f);
          for (const k of this.kept.keys()) {
            if (this.kept.size <= this.max) break;
            this.kept.delete(k);
          }
          return f;
        })
        .finally(() => this.flights.delete(key));
      this.flights.set(key, flight);
    }
    return flight;
  }
}

export const frames = new FrameCache();

/** The longer side of a frame taken here. */
const SIDE = 640;

/**
 * A frame of the video at `url` (the messenger's server of files, or a
 * `blob:`) and its length; `null` when the webview cannot read or decode
 * it in time — a computer without the decoder of its codec, for one. Taken
 * as a chat's sender takes its poster (the order WebKit of iOS needs).
 */
export async function grabFrame(url: string, timeoutMs = 6000): Promise<Frame | null> {
  const p = await videoPoster(url, timeoutMs, SIDE);
  return p ? { src: posterUrl(p), durationMs: p.duration_ms ?? null } : null;
}
