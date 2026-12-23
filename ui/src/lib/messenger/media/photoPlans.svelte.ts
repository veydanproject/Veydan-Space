// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The plans of picked photos as a page reads them: asked when a tile first
// wants one, drawn again when it comes. The answer comes once the smaller
// file is made, seconds on a phone, one photo after another: the tile shows
// the size alone meanwhile and nothing waits on it. A file and a level are
// asked once for the session; a question that failed is asked again when
// the page next needs it, not sooner than `RETRY_AFTER` (videoPlan.ts). The
// channels keep their own book with their own command (`channel_photo_plan`,
// communities/picked.svelte.ts).

import { untrack } from 'svelte';
import { messengerApi } from '../api';
import { PHOTO_QUALITIES, type PhotoQuality } from './photoQuality';
import { asPhotoPlan, type PhotoPlan } from './photoPlan';
import { RETRY_AFTER, type AskPlan } from './videoPlan';

/** Tells the runtime a picked photo is not wanted any more: it stops making it. Never thrown at a page. */
export type ForgetPhoto = (path: string) => Promise<unknown>;

/** The most answers kept: the oldest go first. */
const KEPT = 200;

const key = (path: string, quality: PhotoQuality) => `${quality}\n${path}`;

export class PhotoPlans {
  /** Moves when an answer came, a question failed, or a file was let go: what read a plan reads it again. */
  private tick = $state(0);
  private known = new Map<string, PhotoPlan>();
  /** The preview of a file, whatever level brought it: the same picture at every level. */
  private thumbs = new Map<string, string>();
  /** The questions on their way, each with what tells its answer from that of a question asked before the file was let go. */
  private asking = new Map<string, object>();
  /** When the last question of a file and a level failed (`Date.now()`). */
  private failed = new Map<string, number>();

  constructor(
    private ask: AskPlan = (path, quality) => messengerApi.media.photoPlan(path, quality),
    private forgetIt: ForgetPhoto = (path) => messengerApi.media.photoForget(path),
  ) {}

  /**
   * The plan of a picked photo at a level: `undefined` while it is asked
   * (the tile keeps the place of the second line), `null` when its question
   * failed and is not due again yet (the size alone). An answer that tells
   * nothing (`size` 0: a locked messenger, a path the runtime does not take)
   * is a failure: never kept, asked again at a later need.
   */
  of(path: string, quality: PhotoQuality): PhotoPlan | null | undefined {
    void this.tick;
    if (!path) return undefined;
    const k = key(path, quality);
    const kept = this.known.get(k);
    if (kept) return kept;
    const at = this.failed.get(k);
    // Asked again after a failure: the size alone until the answer, as before it.
    if (this.asking.has(k)) return at === undefined ? undefined : null;
    if (at !== undefined && Date.now() - at < RETRY_AFTER) return null;
    const token = {};
    this.asking.set(k, token);
    let asked: Promise<unknown>;
    try { asked = this.ask(path, quality); } catch (e) { asked = Promise.reject(e); }
    void asked.then(asPhotoPlan, () => null).then((plan) => {
      // The file was let go meanwhile: its answer goes nowhere.
      if (this.asking.get(k) !== token) return;
      this.asking.delete(k);
      if (plan && plan.size > 0) {
        this.failed.delete(k);
        this.known.set(k, plan);
        trim(this.known);
        if (plan.thumb) {
          this.thumbs.set(path, plan.thumb);
          trim(this.thumbs);
        }
      } else {
        this.failed.set(k, Date.now());
        trim(this.failed);
      }
      this.tick++;
    });
    return at === undefined ? undefined : null;
  }

  /**
   * The preview of a picked picture for its tile, a small JPEG the runtime reads as it makes the photo ready at
   * `quality` (asked here when it was not yet): `undefined` until it comes, and for what does not decode. A
   * picked photo is never handed to the page whole: the page drew every file of an album at its full size.
   */
  thumbOf(path: string, quality: PhotoQuality): string | undefined {
    void this.of(path, quality);
    return this.thumbs.get(path);
  }

  /**
   * A picked photo the user took out (or left in a tray emptied unsent):
   * what was learnt of it goes, at every level, and the runtime is told to
   * stop making it, when it was ever asked. Nothing waits on the telling,
   * and its failure is let be.
   */
  forget(path: string) {
    if (!this.drop(path)) return;
    try {
      void this.forgetIt(path).catch(() => {});
    } catch {
      // A runtime with no such command: nothing to stop.
    }
  }

  /**
   * A picked photo that was sent: the runtime gave the file it made away,
   * so what was learnt of it goes, and the same file picked again is asked
   * again (the runtime makes it again ahead). Nothing is told.
   */
  sent(path: string) {
    this.drop(path);
  }

  /** Lets go of what is known or asked of a path, at every level; whether there was any. */
  private drop(path: string): boolean {
    if (!path) return false;
    let had = this.thumbs.delete(path);
    for (const q of PHOTO_QUALITIES) {
      const k = key(path, q);
      if (this.known.delete(k)) had = true;
      if (this.asking.delete(k)) had = true;
      if (this.failed.delete(k)) had = true;
    }
    // Let go from a page's effect too: what moves the tick is not read there.
    if (had) untrack(() => this.tick++);
    return had;
  }
}
function trim(map: Map<string, unknown>) {
  while (map.size > KEPT) map.delete(map.keys().next().value as string);
}

/** The one book of the messenger, for the session. */
export const photoPlans = new PhotoPlans();
