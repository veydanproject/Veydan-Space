// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// The plans of picked videos as a page reads them: asked when a tile first
// wants one, drawn again when it comes. One book of the messenger for the
// session, shared by a chat's strip and the gallery panel: a file and a
// level are asked once. A question that failed is asked again when the page
// next needs it, not sooner than `RETRY_AFTER` (videoPlan.ts). A module whose
// picked files the runtime keeps apart makes its own book with its own
// command: the channels ask `channel_video_plan` (communities/picked.svelte.ts).

import { messengerApi } from '../api';
import type { PhotoQuality } from './photoQuality';
import { PlanCache, type AskPlan, type VideoPlan } from './videoPlan';

export class VideoPlans {
  /** Moves when an answer came, or a question failed: what read a plan reads it again. */
  private tick = $state(0);
  private cache: PlanCache;

  constructor(ask: AskPlan = (path, quality) => messengerApi.media.videoPlan(path, quality)) {
    this.cache = new PlanCache(ask);
  }

  /**
   * The plan of a picked video at a level: `undefined` while it is asked
   * (the tile shows the size alone), `null` when its question failed and
   * is not due again yet.
   */
  of(path: string, quality: PhotoQuality, size: number): VideoPlan | null | undefined {
    void this.tick;
    const known = this.cache.peek(path, quality);
    if (known || !path) return known;
    const failed = this.cache.hasFailed(path, quality);
    if (this.cache.due(path, quality)) void this.cache.get(path, quality, size).then(() => this.tick++);
    return failed ? null : undefined;
  }

  /** This device compresses videos: the choice of a level is shown for them. `false` until an answer says so. */
  get transcoder(): boolean {
    void this.tick;
    if (this.cache.transcoderDue()) void this.cache.transcoder().then(() => this.tick++);
    return this.cache.transcoderKnown() === true;
  }
}

/** The one book of the messenger, for the session. */
export const videoPlans = new VideoPlans();
