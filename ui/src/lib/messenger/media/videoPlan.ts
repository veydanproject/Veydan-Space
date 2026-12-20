// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

// What a picked video becomes at the level of its sending (the owner,
// 2026-12-20: «делай видео»): the runtime reads the file and answers
// whether this device compresses videos at all, whether this one goes as
// it is, and about how large it comes out (`messenger_video_plan`). The
// strip of picked files tells it on the video's tile; the choice
// «SD · HD · Full» is shown for videos only where they can be compressed.

import type { PhotoQuality } from './photoQuality';

/** The answer of `messenger_video_plan`, as the runtime writes it. */
export interface VideoPlan {
  /** This device compresses videos at all (phones); a computer sends every video as it is, for now. */
  transcoder: boolean;
  /** This file goes unchanged at this level. */
  as_is: boolean;
  /** The file's size, bytes. */
  size: number;
  /** About how many bytes it becomes; `null` when it goes as it is, or nobody knows. */
  expected: number | null;
  duration_ms: number | null;
}

/** Asks the runtime; anything may come back, or nothing (an older core). */
export type AskPlan = (path: string, quality: PhotoQuality) => Promise<unknown>;

/** What is said of a video nothing was learnt of: it goes as it is. */
export function noPlan(size: number): VideoPlan {
  return { transcoder: false, as_is: true, size: Math.max(0, size || 0), expected: null, duration_ms: null };
}

const count = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null);

/**
 * The answer read as a plan; one that is not (an older core answers
 * nothing, a failure) is a video that goes as it is. `size`: what the
 * page knows of the file, when the answer tells none.
 */
export function asPlan(raw: unknown, size: number): VideoPlan {
  if (!isPlan(raw)) return noPlan(size);
  const r = raw as Record<string, unknown> & { transcoder: boolean; as_is: boolean };
  return {
    transcoder: r.transcoder,
    as_is: r.as_is,
    size: count(r.size) || Math.max(0, size || 0),
    expected: r.as_is ? null : count(r.expected),
    duration_ms: count(r.duration_ms),
  };
}

/** The most plans kept: the oldest go first. */
const KEPT = 200;

/** A question that failed is asked again at the next need, not sooner than this (ms): a page drawn again asks nothing in a loop. */
export const RETRY_AFTER = 3000;

/**
 * Asks by the name of a command (`messenger_video_plan`; a module that keeps
 * its own picked files names its own, with the same arguments and answer).
 */
export function planAsker(call: (command: string, args: Record<string, unknown>) => Promise<unknown>, command: string): AskPlan {
  return (path, quality) => call(command, { path, quality });
}

/**
 * The plans of one session, each asked once for its file and level: a
 * level chosen back and forth does not read the file again. Only an answer
 * is kept: a question that failed (the core not ready, an older one, a
 * broken answer) is asked again at the next need, after `RETRY_AFTER`, so
 * a failure of a moment never pins a video to «as it is».
 */
export class PlanCache {
  private asked = new Map<string, Promise<VideoPlan | null>>();
  private known = new Map<string, VideoPlan>();
  /** When the last question of a file and a level failed (`Date.now()`). */
  private failed = new Map<string, number>();
  /** What this device said of compressing; `null` until an answer said it. */
  private device: boolean | null = null;
  private probe: Promise<boolean | null> | null = null;
  /** When the last question of the device failed. */
  private probeFailed = 0;

  constructor(private ask: AskPlan) {}

  /** The plan of a file at a level, once it is known; `undefined` while it is asked or never was. */
  peek(path: string, quality: PhotoQuality): VideoPlan | undefined {
    return this.known.get(key(path, quality));
  }

  /** The last question of a file at a level failed and nothing has answered since. */
  hasFailed(path: string, quality: PhotoQuality): boolean {
    return this.failed.has(key(path, quality));
  }

  /** It may be asked now: never asked, or failed longer than `RETRY_AFTER` ago; not while a question is on its way. */
  due(path: string, quality: PhotoQuality): boolean {
    const k = key(path, quality);
    if (this.known.has(k) || this.asked.has(k)) return false;
    const at = this.failed.get(k);
    return at === undefined || Date.now() - at >= RETRY_AFTER;
  }

  /**
   * The plan of a file at a level: asked once, then kept. `null` when the
   * question failed: nothing is kept, the next need asks again.
   */
  get(path: string, quality: PhotoQuality, size: number): Promise<VideoPlan | null> {
    const k = key(path, quality);
    const had = this.asked.get(k);
    if (had) return had;
    const kept = this.known.get(k);
    if (kept) return Promise.resolve(kept);
    const job: Promise<VideoPlan | null> = this.ask(path, quality).then(
      (raw) => (isPlan(raw) ? asPlan(raw, size) : null),
      () => null,
    ).then((plan) => {
      if (this.asked.get(k) !== job) return plan;
      this.asked.delete(k);
      if (plan) {
        this.learn(plan);
        this.failed.delete(k);
        this.known.set(k, plan);
        this.trim();
      } else {
        this.failed.set(k, Date.now());
      }
      return plan;
    });
    this.asked.set(k, job);
    return job;
  }

  /**
   * Whether this device compresses videos: what any answer said, else
   * asked with no file (the runtime answers for the device whatever the
   * file). `null` while nothing answered; a failure is asked again at the
   * next need, after `RETRY_AFTER`.
   */
  transcoder(): Promise<boolean | null> {
    if (this.device !== null) return Promise.resolve(this.device);
    if (this.probe) return this.probe;
    if (this.probeFailed && Date.now() - this.probeFailed < RETRY_AFTER) return Promise.resolve(null);
    const probe: Promise<boolean | null> = this.ask('', 'sd').then(
      (raw) => (isPlan(raw) ? asPlan(raw, 0) : null),
      () => null,
    ).then((plan) => {
      this.probe = null;
      if (plan) this.learn(plan);
      else if (this.device === null) this.probeFailed = Date.now();
      return this.device;
    });
    this.probe = probe;
    return probe;
  }

  /** What is known now of this device: `true`, `false`, `null` while nothing answered. */
  transcoderKnown(): boolean | null {
    return this.device;
  }

  /** The device may be asked now: nothing answered, no question on its way, none failed within `RETRY_AFTER`. */
  transcoderDue(): boolean {
    return this.device === null && !this.probe && (!this.probeFailed || Date.now() - this.probeFailed >= RETRY_AFTER);
  }

  /** Only an answer teaches of the device: once one said it compresses, it does. */
  private learn(plan: VideoPlan) {
    if (plan.transcoder) this.device = true;
    else if (this.device === null) this.device = false;
  }

  private trim() {
    while (this.known.size > KEPT) {
      const first = this.known.keys().next().value as string;
      this.known.delete(first);
    }
    while (this.failed.size > KEPT) {
      const first = this.failed.keys().next().value as string;
      this.failed.delete(first);
    }
  }
}

function isPlan(raw: unknown): boolean {
  if (!raw || typeof raw !== 'object') return false;
  const r = raw as Record<string, unknown>;
  return typeof r.transcoder === 'boolean' && typeof r.as_is === 'boolean';
}

const key = (path: string, quality: PhotoQuality) => `${quality}\n${path}`;

/** What the tile of a picked video says under it. */
export interface PlanLabel {
  /** The file's size; '' when it is not known. */
  size: string;
  /** About what it comes out as, when it is compressed: `≈ 8 MB`. */
  to: string;
  /** The two in one line: `212 MB → ≈ 8 MB`, or the size alone. */
  line: string;
  /** It goes as it is although a level was chosen: this device does not compress videos («без сжатия»). */
  uncompressed: boolean;
  /** Its plan is still asked: the tile keeps the place of the second line, so nothing moves when it comes. */
  pending: boolean;
}

/**
 * The words of a picked video at a level (`quality`: the level it goes at,
 * Full for one «Файл» gave). While its plan is asked (`undefined`): the size
 * alone, the place of the second line kept. Its question failed (`null`):
 * the size alone, nothing promised of what it becomes.
 */
export function planLabel(plan: VideoPlan | null | undefined, quality: PhotoQuality, size: number, fmt: (bytes: number) => string): PlanLabel {
  const total = plan?.size || size;
  const from = total > 0 ? fmt(total) : '';
  const alone = (uncompressed: boolean, pending = false): PlanLabel => ({ size: from, to: '', line: from, uncompressed, pending });
  if (plan === undefined) return alone(false, true);
  if (plan === null) return alone(false);
  if (!plan.transcoder) return alone(quality !== 'full');
  if (plan.as_is || plan.expected == null || !from) return alone(false);
  const to = `≈ ${fmt(plan.expected)}`;
  return { size: from, to, line: `${from} → ${to}`, uncompressed: false, pending: false };
}
